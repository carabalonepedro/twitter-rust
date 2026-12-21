//! The WARP tunnel: TCP connections by host name, carried by a userspace
//! network stack over WireGuard. Nothing on the system's network changes.
//!
//! One task owns everything and only coordinates: [`link`] speaks WireGuard,
//! [`dns`] resolves names, [`flow`] carries one connection.

mod device;
mod dns;
#[cfg(test)]
mod fake_warp;
mod flow;
mod link;

use crate::identity::WarpIdentity;
use crate::proxy::Dialer;
use anyhow::{anyhow, bail, Context, Result};
use dns::{Address, Lookup};
use flow::Flow;
use link::{Link, MAX_DATAGRAM};
use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet};
use smoltcp::socket::{tcp, udp};
use smoltcp::wire::{HardwareAddress, IpCidr};
use socket2::SockRef;
use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use tokio::io::DuplexStream;
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, oneshot};
use tokio::task::{JoinError, JoinSet};
use tokio::time::{interval, sleep, timeout, MissedTickBehavior};
use tracing::{info, warn};

/// Every flow may have 128 KB on its way to us. With the 64 KB Windows gives by
/// default, bursts are dropped and flows wait for retransmissions.
const RECEIVE_BUFFER: usize = 4 * 1024 * 1024;
/// How long one endpoint gets to answer a handshake.
const ENDPOINT_TIMEOUT: Duration = Duration::from_millis(2200);
const HANDSHAKE_RETRY: Duration = Duration::from_millis(700);
const RECONNECT_PAUSE: Duration = Duration::from_secs(2);
/// Callers' streams don't wake the loop, so it looks at them this often.
const BUSY_POLL: Duration = Duration::from_millis(2);
const EPHEMERAL_PORTS: std::ops::Range<u16> = 40_000..64_000;

const MIN_CACHED: Duration = Duration::from_secs(30);
const MAX_CACHED: Duration = Duration::from_secs(300);

type LookupReply = oneshot::Sender<Result<Address>>;
type Resolved = HashMap<String, (Ipv4Addr, Instant)>;

enum Command {
    Resolve(String, LookupReply),
    Connect(SocketAddrV4, flow::Reply),
}

#[derive(Clone)]
pub struct WarpTunnel {
    commands: mpsc::Sender<Command>,
    /// Addresses by host name, and when each expires.
    resolved: Arc<Mutex<Resolved>>,
}

impl WarpTunnel {
    /// Connects to WARP. The tunnel lives until every clone is dropped.
    pub async fn start(identity: WarpIdentity) -> Result<Self> {
        let connection = Connection::establish(&identity).await?;
        let (commands, receiver) = mpsc::channel(512);
        tokio::spawn(Engine::new(identity, connection).run(receiver));
        Ok(Self {
            commands,
            resolved: Arc::default(),
        })
    }

    /// Returns when the tunnel can no longer be used.
    pub async fn closed(&self) {
        self.commands.closed().await;
    }

    async fn resolve(&self, host: &str) -> Result<Ipv4Addr> {
        if let Ok(ip) = host.parse() {
            return Ok(ip);
        }
        let known = self.resolved().get(host).copied();
        if let Some((ip, _)) = known.filter(|(_, expires)| Instant::now() < *expires) {
            return Ok(ip);
        }

        let Address { ip, ttl } = self
            .ask(|reply| Command::Resolve(host.to_string(), reply))
            .await?;
        let now = Instant::now();
        let mut resolved = self.resolved();
        resolved.retain(|_, (_, expires)| now < *expires);
        resolved.insert(host.into(), (ip, now + ttl.clamp(MIN_CACHED, MAX_CACHED)));
        Ok(ip)
    }

    /// Every command gets an answer, at worst that it took too long.
    async fn ask<T>(
        &self,
        command: impl FnOnce(oneshot::Sender<Result<T>>) -> Command,
    ) -> Result<T> {
        let (reply, answer) = oneshot::channel();
        self.commands
            .send(command(reply))
            .await
            .map_err(|_| anyhow!("tunnel closed"))?;
        answer.await.map_err(|_| anyhow!("tunnel closed"))?
    }

    fn resolved(&self) -> MutexGuard<'_, Resolved> {
        self.resolved.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Dialer for WarpTunnel {
    type Stream = DuplexStream;

    async fn dial(&self, host: &str, port: u16) -> Result<DuplexStream> {
        let ip = self.resolve(host).await?;
        self.ask(|reply| Command::Connect(SocketAddrV4::new(ip, port), reply))
            .await
    }
}

/// A working link and the socket that carries it.
struct Connection {
    udp: UdpSocket,
    endpoint: SocketAddr,
    link: Link,
}

impl Connection {
    /// Tries each endpoint in turn until one completes a handshake.
    async fn establish(identity: &WarpIdentity) -> Result<Self> {
        for &endpoint in &identity.endpoints {
            info!("Trying WARP endpoint {}...", endpoint);
            match timeout(ENDPOINT_TIMEOUT, Self::handshake(identity, endpoint)).await {
                Ok(Ok(connection)) => {
                    info!("WARP handshake established ({})", endpoint);
                    return Ok(connection);
                }
                Ok(Err(e)) => warn!("WARP endpoint {} failed: {:#}", endpoint, e),
                Err(_) => warn!("WARP endpoint {} did not answer", endpoint),
            }
        }
        bail!("no WARP endpoint answered")
    }

    async fn handshake(identity: &WarpIdentity, endpoint: SocketAddr) -> Result<Self> {
        let udp = UdpSocket::bind("0.0.0.0:0").await?;
        SockRef::from(&udp).set_recv_buffer_size(RECEIVE_BUFFER)?;
        udp.connect(endpoint).await?;
        let mut link = Link::new(identity);
        let mut datagram = vec![0; MAX_DATAGRAM];
        let mut replies = Vec::new();
        loop {
            if let Some(hello) = link.handshake(Instant::now()) {
                udp.send(hello).await?;
            }
            let retry = sleep(HANDSHAKE_RETRY);
            tokio::pin!(retry);
            loop {
                let received = tokio::select! {
                    received = udp.recv(&mut datagram) => received,
                    _ = &mut retry => break,
                };
                let n = received.context("could not receive")?;
                link.open(&mut datagram[..n], &mut replies, Instant::now());
                for reply in replies.drain(..) {
                    udp.send(&reply).await?;
                }
                if link.has_session() {
                    return Ok(Self {
                        udp,
                        endpoint,
                        link,
                    });
                }
            }
        }
    }
}

/// The state of the task behind a [`WarpTunnel`].
struct Engine {
    identity: WarpIdentity,
    connection: Connection,
    /// Holds at most one attempt, so traffic goes on while it runs.
    reconnecting: JoinSet<Result<Connection>>,
    reconnect_after: Instant,

    started_at: Instant,
    device: device::Queues,
    interface: Interface,
    sockets: SocketSet<'static>,
    /// Each with its socket and local port.
    flows: Vec<(SocketHandle, u16, Flow)>,
    lookups: Vec<(SocketHandle, u16, Lookup, LookupReply)>,
    next_port: u16,
    next_lookup: u16,
}

impl Engine {
    fn new(identity: WarpIdentity, connection: Connection) -> Self {
        let started_at = Instant::now();
        let mut device = device::Queues::default();
        let mut interface = Interface::new(
            Config::new(HardwareAddress::Ip),
            &mut device,
            smoltcp::time::Instant::ZERO,
        );
        interface.update_ip_addrs(|addresses| {
            addresses
                .push(IpCidr::new(identity.local_ip.into(), 32))
                .expect("an interface holds at least one address");
        });
        interface
            .routes_mut()
            .add_default_ipv4_route(Ipv4Addr::new(0, 0, 0, 1))
            .expect("a route table holds at least one route");
        Self {
            identity,
            connection,
            reconnecting: JoinSet::new(),
            reconnect_after: started_at,
            started_at,
            device,
            interface,
            sockets: SocketSet::new(vec![]),
            flows: Vec::new(),
            lookups: Vec::new(),
            next_port: EPHEMERAL_PORTS.start,
            next_lookup: rand::random(),
        }
    }

    async fn run(mut self, mut commands: mpsc::Receiver<Command>) {
        let mut datagram = vec![0; MAX_DATAGRAM];
        let mut tick = interval(Duration::from_millis(250));
        tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            let idle = self.flows.is_empty() && self.lookups.is_empty();
            tokio::select! {
                received = self.connection.udp.recv(&mut datagram) => match received {
                    Ok(n) => self.receive(&mut datagram, n).await,
                    // The network is down or the endpoint refused us. The link
                    // notices the silence; until then, don't spin.
                    Err(_) => sleep(Duration::from_millis(10)).await,
                },
                command = commands.recv() => match command {
                    Some(command) => self.accept(command),
                    None => return,
                },
                Some(attempt) = self.reconnecting.join_next() => self.reconnected(attempt),
                _ = tick.tick() => self.tick().await,
                _ = sleep(BUSY_POLL), if !idle => {}
            }
            self.advance().await;
        }
    }

    /// Takes in a datagram and any others already waiting behind it.
    async fn receive(&mut self, datagram: &mut [u8], mut n: usize) {
        let Connection { udp, link, .. } = &mut self.connection;
        let mut replies = Vec::new();
        for _ in 0..64 {
            let packet = link.open(&mut datagram[..n], &mut replies, Instant::now());
            self.device.incoming.extend(packet);
            match udp.try_recv(datagram) {
                Ok(next) => n = next,
                Err(_) => break,
            }
        }
        for reply in replies {
            let _ = udp.send(&reply).await;
        }
    }

    fn accept(&mut self, command: Command) {
        let now = Instant::now();
        let port = self.free_port();
        match command {
            Command::Resolve(host, reply) => {
                self.next_lookup = self.next_lookup.wrapping_add(1);
                let mut socket = Lookup::socket();
                socket.bind(port).expect("the port is not zero");
                match Lookup::new(self.next_lookup, &host, now) {
                    Ok(lookup) => {
                        let handle = self.sockets.add(socket);
                        self.lookups.push((handle, port, lookup, reply));
                    }
                    Err(e) => drop(reply.send(Err(e))),
                }
            }
            Command::Connect(remote, reply) => {
                let mut socket = Flow::socket();
                match socket.connect(self.interface.context(), remote, port) {
                    Ok(()) => {
                        let handle = self.sockets.add(socket);
                        self.flows.push((handle, port, Flow::new(reply, now)));
                    }
                    Err(e) => drop(reply.send(Err(anyhow!("could not connect: {e}")))),
                }
            }
        }
    }

    fn free_port(&mut self) -> u16 {
        // Memory runs out long before 24,000 ports do
        loop {
            let port = self.next_port;
            self.next_port += 1;
            if self.next_port == EPHEMERAL_PORTS.end {
                self.next_port = EPHEMERAL_PORTS.start;
            }
            let taken = self.flows.iter().any(|(_, used, _)| *used == port)
                || self.lookups.iter().any(|(_, used, ..)| *used == port);
            if !taken {
                return port;
            }
        }
    }

    async fn tick(&mut self) {
        let now = Instant::now();
        let Connection {
            udp,
            endpoint,
            link,
        } = &mut self.connection;
        if let Some(datagram) = link.tick(now) {
            let _ = udp.send(datagram).await;
        }
        if link.is_stalled(now) && self.reconnecting.is_empty() && now >= self.reconnect_after {
            warn!("WARP endpoint {} went quiet; reconnecting...", endpoint);
            let identity = self.identity.clone();
            self.reconnecting
                .spawn(async move { Connection::establish(&identity).await });
        }
    }

    fn reconnected(&mut self, attempt: Result<Result<Connection>, JoinError>) {
        match attempt.unwrap_or_else(|e| Err(e.into())) {
            Ok(connection) => self.connection = connection,
            Err(e) => {
                warn!("WARP reconnection failed: {:#}", e);
                self.reconnect_after = Instant::now() + RECONNECT_PAUSE;
            }
        }
    }

    /// Runs the network stack and sends what it produced.
    async fn advance(&mut self) {
        self.poll_stack();

        let now = Instant::now();
        let mut i = 0;
        while let Some((handle, _, lookup, _)) = self.lookups.get_mut(i) {
            match lookup.step(self.sockets.get_mut::<udp::Socket>(*handle), now) {
                Some(outcome) => {
                    let (handle, _, _, reply) = self.lookups.swap_remove(i);
                    self.sockets.remove(handle);
                    let _ = reply.send(outcome);
                }
                None => i += 1,
            }
        }
        self.flows.retain_mut(|(handle, _, flow)| {
            let over = flow.step(self.sockets.get_mut::<tcp::Socket>(*handle), now);
            if over {
                self.sockets.remove(*handle);
            }
            !over
        });

        self.poll_stack();
        let Connection { udp, link, .. } = &mut self.connection;
        while let Some(packet) = self.device.outgoing.pop_front() {
            if let Some(datagram) = link.seal(&packet, now) {
                let _ = udp.send(datagram).await;
            }
        }
    }

    fn poll_stack(&mut self) {
        let now = self.started_at.elapsed().as_micros() as i64;
        self.interface.poll(
            smoltcp::time::Instant::from_micros(now),
            &mut self.device,
            &mut self.sockets,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::fake_warp::{FakeWarp, BODY};
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn within<T>(seconds: u64, work: impl std::future::Future<Output = T>) -> T {
        timeout(Duration::from_secs(seconds), work)
            .await
            .expect("took too long")
    }

    #[tokio::test]
    async fn dials_by_name_and_delivers_every_byte_then_the_end() {
        let warp = FakeWarp::start().await;
        let tunnel = WarpTunnel::start(warp.identity()).await.unwrap();
        within(20, async {
            let mut stream = tunnel.dial("big.test", 80).await.unwrap();
            stream.write_all(b"send it").await.unwrap();
            // Fall behind, so that data is still queued when the server closes
            sleep(Duration::from_millis(500)).await;
            let mut body = Vec::new();
            stream.read_to_end(&mut body).await.unwrap();
            assert_eq!(body.len(), BODY);
            assert!(body.iter().enumerate().all(|(i, b)| *b == i as u8));
        })
        .await;
    }

    #[tokio::test]
    async fn the_response_survives_finishing_the_request_first() {
        let warp = FakeWarp::start().await;
        let tunnel = WarpTunnel::start(warp.identity()).await.unwrap();
        within(20, async {
            let mut stream = tunnel.dial("big.test", 80).await.unwrap();
            stream.write_all(b"send it").await.unwrap();
            stream.shutdown().await.unwrap();
            sleep(Duration::from_millis(500)).await;
            let mut body = Vec::new();
            stream.read_to_end(&mut body).await.unwrap();
            assert_eq!(body.len(), BODY);
        })
        .await;
    }

    #[tokio::test]
    async fn unreachable_places_fail_quickly() {
        let warp = FakeWarp::start().await;
        let tunnel = WarpTunnel::start(warp.identity()).await.unwrap();
        within(2, async {
            let e = tunnel.dial("none.test", 80).await.unwrap_err();
            assert_eq!(e.to_string(), "host has no address");
            let e = tunnel.dial("big.test", 81).await.unwrap_err();
            assert_eq!(e.to_string(), "connection refused");
        })
        .await;
    }

    #[tokio::test]
    async fn moves_to_another_endpoint_when_one_goes_quiet() {
        let first = FakeWarp::start().await;
        let second = FakeWarp::start().await;
        let mut identity = first.identity();
        identity.endpoints.extend(second.identity().endpoints);
        let tunnel = WarpTunnel::start(identity).await.unwrap();
        tunnel.dial("big.test", 80).await.unwrap();

        drop(first);
        within(9, tunnel.dial("big.test", 80)).await.unwrap();
    }

    #[tokio::test]
    async fn starting_fails_when_no_endpoint_answers() {
        let warp = FakeWarp::start().await;
        let identity = warp.identity();
        drop(warp);
        assert!(WarpTunnel::start(identity).await.is_err());
    }
}
