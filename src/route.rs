//! The WARP route: the local proxy the windows use, and the tunnel behind it.
//!
//! The proxy is there from the start and never changes address. The tunnel
//! comes and goes; requests wait for it for a while, and none of them ever
//! leaves by another way.

use crate::identity;
use crate::proxy::{self, Dialer};
use crate::tunnel::WarpTunnel;
use anyhow::{anyhow, Result};
use serde::Serialize;
use std::future::Future;
use std::net::SocketAddr;
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::{sleep, timeout};
use tracing::{info, warn};

const FIRST_RETRY: Duration = Duration::from_secs(1);
const LAST_RETRY: Duration = Duration::from_secs(15);
/// How long a request waits for the tunnel before it fails.
const PATIENCE: Duration = Duration::from_secs(20);

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum Status {
    #[serde(rename_all = "camelCase")]
    Connecting {
        last_error: Option<String>,
    },
    Ready,
}

pub struct Route {
    proxy: SocketAddr,
    status: watch::Receiver<Status>,
}

/// A dialer that can stop working for good.
pub trait Tunnel: Dialer {
    fn closed(&self) -> impl Future<Output = ()> + Send;
}

impl Tunnel for WarpTunnel {
    async fn closed(&self) {
        self.closed().await;
    }
}

impl Route {
    /// Returns as soon as the proxy listens. Connecting goes on behind it,
    /// for as long as it takes.
    pub async fn start() -> Result<Self> {
        Self::over(|| async { WarpTunnel::start(identity::load_or_register().await?).await }).await
    }

    async fn over<T, C, F>(connect: C) -> Result<Self>
    where
        T: Tunnel,
        C: Fn() -> F + Send + 'static,
        F: Future<Output = Result<T>> + Send + 'static,
    {
        let (tunnel, current) = watch::channel(None);
        let (report, status) = watch::channel(Status::Connecting { last_error: None });
        let proxy = proxy::start(WhenConnected(current)).await?;
        tokio::spawn(keep_connected(connect, tunnel, report));
        Ok(Self { proxy, status })
    }

    pub fn proxy_url(&self) -> String {
        format!("http://{}", self.proxy)
    }

    pub fn status(&self) -> Status {
        self.status.borrow().clone()
    }

    pub async fn ready(&self) {
        let mut status = self.status.clone();
        // Fails only if the runtime is shutting down
        let _ = status.wait_for(|status| *status == Status::Ready).await;
    }
}

async fn keep_connected<T, C, F>(
    connect: C,
    tunnel: watch::Sender<Option<T>>,
    report: watch::Sender<Status>,
) where
    T: Tunnel,
    C: Fn() -> F,
    F: Future<Output = Result<T>>,
{
    let mut pause = FIRST_RETRY;
    loop {
        let problem = match connect().await {
            Ok(connected) => {
                info!("WARP route is ready");
                pause = FIRST_RETRY;
                tunnel.send_replace(Some(connected.clone()));
                report.send_replace(Status::Ready);
                connected.closed().await;
                tunnel.send_replace(None);
                anyhow!("the tunnel stopped")
            }
            Err(e) => e,
        };
        warn!("WARP route is down: {:#}", problem);
        report.send_replace(Status::Connecting {
            last_error: Some(format!("{problem:#}")),
        });
        sleep(pause).await;
        pause = (pause * 2).min(LAST_RETRY);
    }
}

#[derive(Clone)]
struct WhenConnected<T>(watch::Receiver<Option<T>>);

impl<T: Tunnel> Dialer for WhenConnected<T> {
    type Stream = T::Stream;

    async fn dial(&self, host: &str, port: u16) -> Result<T::Stream> {
        let mut current = self.0.clone();
        let tunnel = timeout(PATIENCE, current.wait_for(Option::is_some))
            .await
            .map_err(|_| anyhow!("WARP is not connected"))??
            .clone()
            .expect("waited for a tunnel");
        tunnel.dial(host, port).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Arc;
    use tokio::io::{duplex, AsyncReadExt, AsyncWriteExt, DuplexStream};
    use tokio::net::TcpStream;
    use tokio::sync::Notify;

    /// Refuses every connection, which is enough to see that it was asked.
    #[derive(Clone, Default)]
    struct FakeTunnel {
        dialed: Arc<AtomicU32>,
        broken: Arc<Notify>,
    }

    impl Dialer for FakeTunnel {
        type Stream = DuplexStream;

        async fn dial(&self, _host: &str, _port: u16) -> Result<DuplexStream> {
            self.dialed.fetch_add(1, Ordering::SeqCst);
            Ok(duplex(16).0)
        }
    }

    impl Tunnel for FakeTunnel {
        async fn closed(&self) {
            self.broken.notified().await;
        }
    }

    #[tokio::test]
    async fn requests_made_while_connecting_wait_for_the_tunnel() {
        let tunnel = FakeTunnel::default();
        let attempts = Arc::new(AtomicU32::new(0));
        let (theirs, counter) = (tunnel.clone(), attempts.clone());
        let route = Route::over(move || {
            let (tunnel, attempt) = (theirs.clone(), counter.fetch_add(1, Ordering::SeqCst));
            async move {
                match attempt {
                    0 => Err(anyhow!("offline")),
                    _ => Ok(tunnel),
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(route.status(), Status::Connecting { last_error: None });

        let mut client = TcpStream::connect(route.proxy).await.unwrap();
        client
            .write_all(b"CONNECT x.com:443 HTTP/1.1\r\n\r\n")
            .await
            .unwrap();
        sleep(Duration::from_millis(200)).await;
        assert_eq!(tunnel.dialed.load(Ordering::SeqCst), 0);
        assert_eq!(
            route.status(),
            Status::Connecting {
                last_error: Some("offline".into())
            }
        );

        let mut answer = [0; 12];
        client.read_exact(&mut answer).await.unwrap();
        assert_eq!(&answer, b"HTTP/1.1 200");
        assert_eq!(tunnel.dialed.load(Ordering::SeqCst), 1);
        assert_eq!(route.status(), Status::Ready);
    }

    #[tokio::test]
    async fn a_tunnel_that_stops_is_replaced() {
        let tunnel = FakeTunnel::default();
        let attempts = Arc::new(AtomicU32::new(0));
        let (theirs, counter) = (tunnel.clone(), attempts.clone());
        let route = Route::over(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            let tunnel = theirs.clone();
            async move { Ok(tunnel) }
        })
        .await
        .unwrap();
        route.ready().await;
        tunnel.broken.notify_one();
        sleep(Duration::from_millis(200)).await;
        assert_ne!(route.status(), Status::Ready);
        timeout(FIRST_RETRY * 3, route.ready()).await.unwrap();
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn the_page_gets_plain_json() {
        let connecting = Status::Connecting {
            last_error: Some("offline".into()),
        };
        assert_eq!(
            serde_json::to_string(&connecting).unwrap(),
            r#"{"state":"connecting","lastError":"offline"}"#
        );
        assert_eq!(
            serde_json::to_string(&Status::Ready).unwrap(),
            r#"{"state":"ready"}"#
        );
    }
}
