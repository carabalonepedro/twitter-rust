//! The local HTTP proxy the web view uses. It understands just enough HTTP to
//! learn where a client wants to go, and hands the rest to a [`Dialer`].

use anyhow::{anyhow, bail, Result};
use std::future::Future;
use std::net::SocketAddr;
use std::time::Duration;
use tokio::io::{copy_bidirectional, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tracing::{debug, info};

const MAX_HEAD: usize = 16 * 1024;

/// Opens connections by host name. Resolving the name is the dialer's job.
pub trait Dialer: Clone + Send + Sync + 'static {
    type Stream: AsyncRead + AsyncWrite + Unpin + Send;

    fn dial(&self, host: &str, port: u16) -> impl Future<Output = Result<Self::Stream>> + Send;
}

/// Listens on a free local port and serves until the runtime ends.
pub async fn start(dialer: impl Dialer) -> Result<SocketAddr> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    info!("Local WARP HTTP proxy listening on http://{}", addr);

    tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((client, _)) => {
                    let dialer = dialer.clone();
                    tokio::spawn(async move {
                        if let Err(e) = serve(client, dialer).await {
                            debug!("Proxy connection ended: {:#}", e);
                        }
                    });
                }
                Err(e) => {
                    debug!("Proxy accept error: {}", e);
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }
    });

    Ok(addr)
}

async fn serve(mut client: TcpStream, dialer: impl Dialer) -> Result<()> {
    let _ = client.set_nodelay(true);
    let Some((head, body_start)) = read_head(&mut client).await? else {
        return Ok(());
    };

    let request = match Request::parse(&head) {
        Ok(request) => request,
        Err(e) => {
            respond(&mut client, "400 Bad Request").await;
            return Err(e);
        }
    };
    let mut upstream = match dialer.dial(&request.host, request.port).await {
        Ok(upstream) => upstream,
        Err(e) => {
            respond(&mut client, "502 Bad Gateway").await;
            return Err(e.context(format!("{}:{}", request.host, request.port)));
        }
    };

    match request.forwarded_head {
        Some(head) => upstream.write_all(head.as_bytes()).await?,
        None => {
            client
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .await?
        }
    }
    upstream.write_all(&body_start).await?;
    copy_bidirectional(&mut client, &mut upstream).await?;
    Ok(())
}

/// Returns the request head and whatever was read past it, or `None` if the
/// client left without asking for anything.
async fn read_head(client: &mut TcpStream) -> Result<Option<(String, Vec<u8>)>> {
    let mut buf = Vec::with_capacity(4096);
    loop {
        if client.read_buf(&mut buf).await? == 0 {
            return Ok(None);
        }
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let rest = buf.split_off(end + 4);
            buf.truncate(end);
            return Ok(Some((String::from_utf8(buf)?, rest)));
        }
        if buf.len() > MAX_HEAD {
            respond(client, "431 Request Header Fields Too Large").await;
            bail!("HTTP header too large");
        }
    }
}

async fn respond(client: &mut TcpStream, status: &str) {
    let response = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    let _ = client.write_all(response.as_bytes()).await;
}

#[derive(Debug, PartialEq)]
struct Request {
    host: String,
    port: u16,
    /// What to send upstream first. `None` for CONNECT, which sends nothing.
    forwarded_head: Option<String>,
}

impl Request {
    fn parse(head: &str) -> Result<Self> {
        let (request_line, headers) = head.split_once("\r\n").unwrap_or((head, ""));
        let mut parts = request_line.split_whitespace();
        let (Some(method), Some(target), Some(version)) =
            (parts.next(), parts.next(), parts.next())
        else {
            bail!("malformed request line");
        };

        if method.eq_ignore_ascii_case("CONNECT") {
            let (host, port) = target
                .rsplit_once(':')
                .ok_or_else(|| anyhow!("CONNECT without a port"))?;
            return Ok(Self {
                host: host.trim_matches(['[', ']']).to_string(),
                port: port.parse()?,
                forwarded_head: None,
            });
        }

        let url = url::Url::parse(target)?;
        if url.scheme() != "http" {
            bail!("unsupported scheme {}", url.scheme());
        }
        let host = url.host_str().ok_or_else(|| anyhow!("missing host"))?;
        let mut forwarded = format!("{method} {}", url.path());
        if let Some(query) = url.query() {
            forwarded.push('?');
            forwarded.push_str(query);
        }
        forwarded.push_str(&format!(" {version}\r\n"));
        // One request per connection: the next one may be for another host
        for header in headers.split("\r\n").filter(|line| !line.is_empty()) {
            let name = header.split(':').next().unwrap_or_default().trim();
            let hop_by_hop = ["connection", "proxy-connection", "keep-alive"]
                .iter()
                .any(|h| name.eq_ignore_ascii_case(h));
            if !hop_by_hop {
                forwarded.push_str(header);
                forwarded.push_str("\r\n");
            }
        }
        forwarded.push_str("Connection: close\r\n\r\n");
        Ok(Self {
            host: host.trim_matches(['[', ']']).to_string(),
            port: url.port().unwrap_or(80),
            forwarded_head: Some(forwarded),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::{duplex, DuplexStream};

    /// Hands out in-memory connections, and keeps the other end of each.
    #[derive(Clone, Default)]
    struct FakeDialer {
        dialed: Arc<Mutex<Vec<(String, u16, DuplexStream)>>>,
        refuses: bool,
    }

    impl Dialer for FakeDialer {
        type Stream = DuplexStream;

        async fn dial(&self, host: &str, port: u16) -> Result<DuplexStream> {
            if self.refuses {
                bail!("refused");
            }
            let (near, far) = duplex(4096);
            self.dialed.lock().unwrap().push((host.into(), port, far));
            Ok(near)
        }
    }

    async fn request(dialer: &FakeDialer, text: &str) -> TcpStream {
        let addr = start(dialer.clone()).await.unwrap();
        let mut client = TcpStream::connect(addr).await.unwrap();
        client.write_all(text.as_bytes()).await.unwrap();
        client
    }

    async fn read_some(stream: &mut (impl AsyncRead + Unpin)) -> String {
        let mut buf = vec![0; 4096];
        let n = stream.read(&mut buf).await.unwrap();
        String::from_utf8(buf[..n].to_vec()).unwrap()
    }

    #[tokio::test]
    async fn connect_opens_a_tunnel_and_keeps_early_bytes() {
        let dialer = FakeDialer::default();
        let mut client = request(&dialer, "CONNECT x.com:443 HTTP/1.1\r\n\r\nhello").await;
        assert!(read_some(&mut client).await.starts_with("HTTP/1.1 200"));

        let (host, port, mut far) = dialer.dialed.lock().unwrap().pop().unwrap();
        assert_eq!((host.as_str(), port), ("x.com", 443));
        assert_eq!(read_some(&mut far).await, "hello");
        far.write_all(b"world").await.unwrap();
        assert_eq!(read_some(&mut client).await, "world");
    }

    #[tokio::test]
    async fn the_client_sees_the_end_of_the_response() {
        let dialer = FakeDialer::default();
        let mut client = request(&dialer, "GET http://a.test/ HTTP/1.1\r\n\r\n").await;
        let mut far = loop {
            if let Some((_, _, far)) = dialer.dialed.lock().unwrap().pop() {
                break far;
            }
            tokio::task::yield_now().await;
        };
        read_some(&mut far).await;
        far.write_all(b"HTTP/1.1 200 OK\r\n\r\nbody").await.unwrap();
        far.shutdown().await.unwrap();
        let mut response = String::new();
        client.read_to_string(&mut response).await.unwrap();
        assert!(response.ends_with("body"));
    }

    #[tokio::test]
    async fn both_kinds_of_request_report_a_failed_dial() {
        let dialer = FakeDialer {
            refuses: true,
            ..Default::default()
        };
        for text in [
            "CONNECT x.com:443 HTTP/1.1\r\n\r\n",
            "GET http://x.com/ HTTP/1.1\r\n\r\n",
        ] {
            let mut client = request(&dialer, text).await;
            assert!(read_some(&mut client).await.starts_with("HTTP/1.1 502"));
        }
    }

    #[tokio::test]
    async fn a_malformed_request_is_answered() {
        let mut client = request(&FakeDialer::default(), "nonsense\r\n\r\n").await;
        assert!(read_some(&mut client).await.starts_with("HTTP/1.1 400"));
    }

    #[test]
    fn plain_requests_are_rewritten_for_the_origin() {
        let request = Request::parse(
            "GET http://a.test:8080/p?q=1 HTTP/1.1\r\nHost: a.test:8080\r\nProxy-Connection: keep-alive",
        )
        .unwrap();
        assert_eq!(
            request,
            Request {
                host: "a.test".into(),
                port: 8080,
                forwarded_head: Some(
                    "GET /p?q=1 HTTP/1.1\r\nHost: a.test:8080\r\nConnection: close\r\n\r\n".into()
                ),
            }
        );
    }

    #[test]
    fn connect_accepts_an_ipv6_literal() {
        let request = Request::parse("CONNECT [::1]:443 HTTP/1.1").unwrap();
        assert_eq!((request.host.as_str(), request.port), ("::1", 443));
    }
}
