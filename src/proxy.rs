use crate::tunnel::WarpTunnel;
use anyhow::{anyhow, Result};
use std::net::SocketAddr;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tracing::{debug, info};

pub async fn start_http_proxy(tunnel: WarpTunnel) -> Result<SocketAddr> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    info!("Local WARP HTTP proxy listening on http://{}", addr);

    tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, _peer)) => {
                    let tun = tunnel.clone();
                    tokio::spawn(async move {
                        if let Err(e) = handle_client(stream, tun).await {
                            debug!("Proxy connection ended: {:#}", e);
                        }
                    });
                }
                Err(e) => {
                    debug!("Proxy accept error: {}", e);
                }
            }
        }
    });

    Ok(addr)
}

async fn handle_client(mut client: TcpStream, tunnel: WarpTunnel) -> Result<()> {
    let _ = client.set_nodelay(true);

    // Read HTTP request header (up to 16KB)
    let mut buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 2048];
    let header_end = loop {
        let n = client.read(&mut tmp).await?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = find_header_end(&buf) {
            break pos;
        }
        if buf.len() > 16384 {
            return Err(anyhow!("HTTP header too large"));
        }
    };

    let header_str = std::str::from_utf8(&buf[..header_end])?;
    let first_line = header_str
        .lines()
        .next()
        .ok_or_else(|| anyhow!("empty HTTP request"))?;

    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");
    let version = parts.next().unwrap_or("HTTP/1.1");

    if method.eq_ignore_ascii_case("CONNECT") {
        let (host, port) = split_host_port(target, 443)?;
        debug!("CONNECT {}:{}", host, port);

        let ip = match tunnel.resolve_dns(&host).await {
            Ok(ip) => ip,
            Err(e) => {
                let _ = client
                    .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n")
                    .await;
                return Err(e);
            }
        };

        let mut upstream = match tunnel.connect_tcp(ip, port).await {
            Ok(s) => s,
            Err(e) => {
                let _ = client
                    .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n")
                    .await;
                return Err(e);
            }
        };

        client
            .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .await?;

        // Forward any trailing bytes read past the CONNECT headers
        let extra = &buf[header_end + 4..];
        if !extra.is_empty() {
            upstream.write_all(extra).await?;
        }

        let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
    } else {
        // Plain HTTP proxy request: e.g. GET http://example.com/foo HTTP/1.1
        let parsed = url::Url::parse(target)?;
        let host = parsed
            .host_str()
            .ok_or_else(|| anyhow!("missing host in HTTP request"))?
            .to_string();
        let port = parsed.port().unwrap_or(80);
        let mut path = parsed.path().to_string();
        if let Some(q) = parsed.query() {
            path.push('?');
            path.push_str(q);
        }

        let ip = tunnel.resolve_dns(&host).await?;
        let mut upstream = tunnel.connect_tcp(ip, port).await?;

        // Rewrite request line from absolute-URI to origin-form
        let rest_headers = header_str
            .find("\r\n")
            .map(|i| &header_str[i..])
            .unwrap_or("");
        let rewritten = format!("{} {} {}{}\r\n\r\n", method, path, version, rest_headers);
        upstream.write_all(rewritten.as_bytes()).await?;

        let extra = &buf[header_end + 4..];
        if !extra.is_empty() {
            upstream.write_all(extra).await?;
        }

        let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
    }

    Ok(())
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn split_host_port(target: &str, default_port: u16) -> Result<(String, u16)> {
    if let Some((h, p)) = target.rsplit_once(':') {
        if let Ok(port) = p.parse::<u16>() {
            return Ok((h.trim_matches(['[', ']']).to_string(), port));
        }
    }
    Ok((target.to_string(), default_port))
}
