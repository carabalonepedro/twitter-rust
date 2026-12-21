use crate::proxy::Dialer;
use crate::warp_config::WarpConfig;
use anyhow::{anyhow, Result};
use boringtun::noise::{Tunn, TunnResult};
use boringtun::x25519::{PublicKey, StaticSecret};
use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet};
use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::socket::{tcp, udp};
use smoltcp::time::Instant as SmolInstant;
use smoltcp::wire::{HardwareAddress, IpAddress, IpCidr, IpEndpoint, Ipv4Address};
use std::collections::{HashMap, VecDeque};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::net::UdpSocket;
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{mpsc, oneshot, Mutex};
use tracing::{debug, info, warn};

const MTU: usize = 1280;
const MAX_WG_PKT: usize = 2048;
const TCP_BUF_SIZE: usize = 131_072; // 128 KB per socket for smooth video/timeline streaming

const FALLBACK_ENDPOINTS: &[&str] = &[
    "162.159.192.1:2408",
    "162.159.192.1:4500",
    "162.159.192.1:500",
    "162.159.192.1:1701",
    "162.159.193.1:2408",
    "162.159.193.1:4500",
    "162.159.193.10:2408",
    "162.159.195.1:2408",
    "162.159.195.1:4500",
];

struct VirtualDevice {
    rx_queue: VecDeque<Vec<u8>>,
    tx_queue: VecDeque<Vec<u8>>,
}

impl VirtualDevice {
    fn new() -> Self {
        Self {
            rx_queue: VecDeque::with_capacity(128),
            tx_queue: VecDeque::with_capacity(128),
        }
    }
}

struct VirtualRxToken(Vec<u8>);

impl RxToken for VirtualRxToken {
    fn consume<R, F>(self, f: F) -> R
    where
        F: FnOnce(&[u8]) -> R,
    {
        f(&self.0)
    }
}

struct VirtualTxToken<'a>(&'a mut VecDeque<Vec<u8>>);

impl<'a> TxToken for VirtualTxToken<'a> {
    fn consume<R, F>(self, len: usize, f: F) -> R
    where
        F: FnOnce(&mut [u8]) -> R,
    {
        let mut buf = vec![0u8; len];
        let res = f(&mut buf);
        self.0.push_back(buf);
        res
    }
}

impl Device for VirtualDevice {
    type RxToken<'a> = VirtualRxToken;
    type TxToken<'a> = VirtualTxToken<'a>;

    fn receive(&mut self, _timestamp: SmolInstant) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        let pkt = self.rx_queue.pop_front()?;
        Some((VirtualRxToken(pkt), VirtualTxToken(&mut self.tx_queue)))
    }

    fn transmit(&mut self, _timestamp: SmolInstant) -> Option<Self::TxToken<'_>> {
        Some(VirtualTxToken(&mut self.tx_queue))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ip;
        caps.max_transmission_unit = MTU;
        caps
    }
}

enum TunnelCommand {
    ConnectTcp {
        ip: Ipv4Addr,
        port: u16,
        reply: oneshot::Sender<Result<DuplexStream>>,
    },
    ResolveDns {
        host: String,
        reply: oneshot::Sender<Result<Ipv4Addr>>,
    },
}

struct TcpBridge {
    handle: SocketHandle,
    local_port: u16,
    from_app: mpsc::Receiver<Vec<u8>>,
    to_app: mpsc::Sender<Vec<u8>>,
    pending_write: Vec<u8>,
    pending_read: Vec<u8>,
    connect_reply: Option<oneshot::Sender<Result<DuplexStream>>>,
    client_stream: Option<DuplexStream>,
    app_closed_write: bool,
    created_at: Instant,
}

struct DnsQuery {
    handle: SocketHandle,
    local_port: u16,
    tx_id: u16,
    query_bytes: Vec<u8>,
    attempts: u8,
    last_sent: Instant,
    reply: oneshot::Sender<Result<Ipv4Addr>>,
    created_at: Instant,
}

#[derive(Clone)]
pub struct WarpTunnel {
    cmd_tx: mpsc::Sender<TunnelCommand>,
    dns_cache: Arc<Mutex<HashMap<String, (Ipv4Addr, Instant)>>>,
}

impl WarpTunnel {
    pub async fn start(cfg: WarpConfig) -> Result<Self> {
        let secret = cfg.private_secret()?;
        let secret_bytes = secret.to_bytes();
        let peer_pub = cfg.peer_public()?;
        let primary_endpoint = cfg.endpoint_addr()?;
        let local_ip = cfg.local_ip()?;
        let reserved = cfg.reserved_bytes();

        let mut candidates = vec![primary_endpoint];
        for ep_str in FALLBACK_ENDPOINTS {
            if let Ok(ep) = ep_str.parse::<SocketAddr>() {
                if !candidates.contains(&ep) {
                    candidates.push(ep);
                }
            }
        }

        let (udp, endpoint, tunn) =
            connect_best_endpoint(secret_bytes, peer_pub, reserved, &candidates).await?;
        info!("Cloudflare WARP handshake established ({})", endpoint);

        let (cmd_tx, cmd_rx) = mpsc::channel::<TunnelCommand>(512);

        tokio::spawn(async move {
            if let Err(e) = run_tunnel_loop(
                udp,
                endpoint,
                secret_bytes,
                peer_pub,
                candidates,
                local_ip,
                reserved,
                tunn,
                cmd_rx,
            )
            .await
            {
                warn!("WARP tunnel loop exited with error: {:#}", e);
            }
        });

        Ok(Self {
            cmd_tx,
            dns_cache: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    async fn resolve_dns(&self, host: &str) -> Result<Ipv4Addr> {
        if let Ok(ip) = host.parse::<Ipv4Addr>() {
            return Ok(ip);
        }

        {
            let cache = self.dns_cache.lock().await;
            if let Some((ip, exp)) = cache.get(host) {
                if Instant::now() < *exp {
                    return Ok(*ip);
                }
            }
        }

        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(TunnelCommand::ResolveDns {
                host: host.to_string(),
                reply: tx,
            })
            .await
            .map_err(|_| anyhow!("tunnel closed"))?;

        let ip = tokio::time::timeout(Duration::from_secs(8), rx)
            .await
            .map_err(|_| anyhow!("DNS timeout for {}", host))??
            ?;

        {
            let mut cache = self.dns_cache.lock().await;
            cache.insert(host.to_string(), (ip, Instant::now() + Duration::from_secs(300)));
        }

        Ok(ip)
    }

    async fn connect_tcp(&self, ip: Ipv4Addr, port: u16) -> Result<DuplexStream> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(TunnelCommand::ConnectTcp { ip, port, reply: tx })
            .await
            .map_err(|_| anyhow!("tunnel closed"))?;

        tokio::time::timeout(Duration::from_secs(12), rx)
            .await
            .map_err(|_| anyhow!("TCP connect timeout to {}:{}", ip, port))??
    }
}

impl Dialer for WarpTunnel {
    type Stream = DuplexStream;

    async fn dial(&self, host: &str, port: u16) -> Result<DuplexStream> {
        let ip = self.resolve_dns(host).await?;
        self.connect_tcp(ip, port).await
    }
}

async fn connect_best_endpoint(
    secret_bytes: [u8; 32],
    peer_pub: PublicKey,
    reserved: [u8; 3],
    candidates: &[SocketAddr],
) -> Result<(UdpSocket, SocketAddr, Tunn)> {
    for &ep in candidates {
        info!("Trying Cloudflare WARP endpoint {}...", ep);
        let udp = UdpSocket::bind("0.0.0.0:0").await?;
        if udp.connect(ep).await.is_err() {
            continue;
        }

        let mut tunn = Tunn::new(
            StaticSecret::from(secret_bytes),
            peer_pub,
            None,
            Some(20),
            0,
            None,
        );
        let mut wg_out = vec![0u8; MAX_WG_PKT];
        let mut udp_buf = vec![0u8; MAX_WG_PKT];
        let mut wg_dec = vec![0u8; MAX_WG_PKT];

        let deadline = Instant::now() + Duration::from_millis(2200);
        let mut last_send = Instant::now() - Duration::from_secs(10);

        while Instant::now() < deadline {
            if last_send.elapsed() >= Duration::from_millis(700) {
                if let TunnResult::WriteToNetwork(pkt) =
                    tunn.format_handshake_initiation(&mut wg_out, false)
                {
                    let _ = send_wg_packet(&udp, pkt, reserved).await;
                    last_send = Instant::now();
                }
            }

            let wait = deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(300));
            if let Ok(Ok(n)) = tokio::time::timeout(wait, udp.recv(&mut udp_buf)).await {
                if n >= 4 {
                    udp_buf[1] = 0;
                    udp_buf[2] = 0;
                    udp_buf[3] = 0;
                }
                let mut res = tunn.decapsulate(None, &udp_buf[..n], &mut wg_dec);
                loop {
                    match res {
                        TunnResult::WriteToNetwork(pkt) => {
                            let _ = send_wg_packet(&udp, pkt, reserved).await;
                            res = tunn.decapsulate(None, &[], &mut wg_dec);
                        }
                        TunnResult::Done
                        | TunnResult::WriteToTunnelV4(_, _)
                        | TunnResult::WriteToTunnelV6(_, _) => {
                            break;
                        }
                        TunnResult::Err(e) => {
                            debug!("Probe decapsulate err on {}: {:?}", ep, e);
                            break;
                        }
                    }
                }
                if tunn.time_since_last_handshake().is_some() {
                    return Ok((udp, ep, tunn));
                }
            }
        }
        warn!("WARP endpoint {} did not respond in time, trying next...", ep);
    }

    Err(anyhow!(
        "Could not establish Cloudflare WARP handshake on any endpoint"
    ))
}

async fn send_wg_packet(udp: &UdpSocket, packet: &[u8], reserved: [u8; 3]) -> std::io::Result<()> {
    if packet.len() >= 4 {
        let mut buf = packet.to_vec();
        buf[1] = reserved[0];
        buf[2] = reserved[1];
        buf[3] = reserved[2];
        udp.send(&buf).await?;
    } else {
        udp.send(packet).await?;
    }
    Ok(())
}

fn alloc_ephemeral_port(
    next_port: &mut u16,
    tcp_bridges: &[TcpBridge],
    dns_queries: &[DnsQuery],
) -> u16 {
    for _ in 0..24000 {
        let p = *next_port;
        *next_port = if *next_port >= 64000 { 40000 } else { *next_port + 1 };
        let in_use = tcp_bridges.iter().any(|b| b.local_port == p)
            || dns_queries.iter().any(|q| q.local_port == p);
        if !in_use {
            return p;
        }
    }
    *next_port
}

async fn process_wg_datagram(
    udp: &UdpSocket,
    tunn: &mut Tunn,
    reserved: [u8; 3],
    datagram: &mut [u8],
    wg_dec_buf: &mut [u8],
    device: &mut VirtualDevice,
) {
    if datagram.len() >= 4 {
        datagram[1] = 0;
        datagram[2] = 0;
        datagram[3] = 0;
    }
    let mut res = tunn.decapsulate(None, datagram, wg_dec_buf);
    loop {
        match res {
            TunnResult::WriteToNetwork(pkt) => {
                let _ = send_wg_packet(udp, pkt, reserved).await;
                res = tunn.decapsulate(None, &[], wg_dec_buf);
            }
            TunnResult::WriteToTunnelV4(pkt, _) => {
                device.rx_queue.push_back(pkt.to_vec());
                break;
            }
            TunnResult::WriteToTunnelV6(_, _) | TunnResult::Done => {
                break;
            }
            TunnResult::Err(e) => {
                debug!("WireGuard decapsulate err: {:?}", e);
                break;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_tunnel_loop(
    mut udp: UdpSocket,
    mut current_endpoint: SocketAddr,
    secret_bytes: [u8; 32],
    peer_pub: PublicKey,
    candidates: Vec<SocketAddr>,
    local_ip: Ipv4Addr,
    reserved: [u8; 3],
    mut tunn: Tunn,
    mut cmd_rx: mpsc::Receiver<TunnelCommand>,
) -> Result<()> {
    let mut device = VirtualDevice::new();
    let start_time = Instant::now();
    let now_smol = |start: Instant| -> SmolInstant {
        SmolInstant::from_millis(start.elapsed().as_millis() as i64)
    };

    let config = Config::new(HardwareAddress::Ip);
    let mut iface = Interface::new(config, &mut device, now_smol(start_time));
    let octets = local_ip.octets();
    iface.update_ip_addrs(|addrs| {
        addrs
            .push(IpCidr::new(
                IpAddress::Ipv4(Ipv4Address::new(octets[0], octets[1], octets[2], octets[3])),
                32,
            ))
            .unwrap();
    });
    iface
        .routes_mut()
        .add_default_ipv4_route(Ipv4Address::new(0, 0, 0, 1))
        .unwrap();

    let mut sockets = SocketSet::new(vec![]);
    let mut tcp_bridges: Vec<TcpBridge> = Vec::new();
    let mut dns_queries: Vec<DnsQuery> = Vec::new();
    let mut next_ephemeral_port: u16 = 40000;
    let mut next_dns_id: u16 = 0x1234;

    let mut wg_out = vec![0u8; MAX_WG_PKT];
    let mut udp_buf = vec![0u8; MAX_WG_PKT];
    let mut wg_dec_buf = vec![0u8; MAX_WG_PKT];
    let mut tick_wg = tokio::time::interval(Duration::from_millis(250));
    tick_wg.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut last_rx_from_warp = Instant::now();
    let mut last_tx_since_rx: Option<Instant> = None;

    loop {
        // Compute optimal poll delay from smoltcp (caps at 2ms when active sockets exist, 25ms when idle)
        let poll_wait = if tcp_bridges.is_empty() && dns_queries.is_empty() {
            Duration::from_millis(25)
        } else {
            let smol_delay = iface
                .poll_delay(now_smol(start_time), &sockets)
                .map(|d| Duration::from_millis(d.total_millis().max(1)))
                .unwrap_or(Duration::from_millis(2));
            smol_delay.min(Duration::from_millis(2))
        };

        tokio::select! {
            recv = udp.recv(&mut udp_buf) => {
                if let Ok(n) = recv {
                    last_rx_from_warp = Instant::now();
                    last_tx_since_rx = None;
                    process_wg_datagram(&udp, &mut tunn, reserved, &mut udp_buf[..n], &mut wg_dec_buf, &mut device).await;

                    // Drain any additional buffered UDP datagrams in one burst for high throughput
                    for _ in 0..64 {
                        match udp.try_recv(&mut udp_buf) {
                            Ok(m) if m > 0 => {
                                process_wg_datagram(&udp, &mut tunn, reserved, &mut udp_buf[..m], &mut wg_dec_buf, &mut device).await;
                            }
                            _ => break,
                        }
                    }
                }
            }

            cmd = cmd_rx.recv() => {
                let Some(cmd) = cmd else { break };
                match cmd {
                    TunnelCommand::ConnectTcp { ip, port, reply } => {
                        let rx_buf = tcp::SocketBuffer::new(vec![0u8; TCP_BUF_SIZE]);
                        let tx_buf = tcp::SocketBuffer::new(vec![0u8; TCP_BUF_SIZE]);
                        let mut sock = tcp::Socket::new(rx_buf, tx_buf);
                        sock.set_nagle_enabled(false);
                        sock.set_keep_alive(Some(smoltcp::time::Duration::from_secs(30)));
                        let local_port = alloc_ephemeral_port(&mut next_ephemeral_port, &tcp_bridges, &dns_queries);

                        let o = ip.octets();
                        let remote = IpEndpoint::new(
                            IpAddress::Ipv4(Ipv4Address::new(o[0], o[1], o[2], o[3])),
                            port,
                        );

                        if let Err(e) = sock.connect(iface.context(), remote, local_port) {
                            let _ = reply.send(Err(anyhow!("smoltcp connect error: {:?}", e)));
                            continue;
                        }

                        let handle = sockets.add(sock);
                        let (client_stream, bridge_stream) = tokio::io::duplex(TCP_BUF_SIZE);
                        let (to_app_tx, mut to_app_rx) = mpsc::channel::<Vec<u8>>(128);
                        let (from_app_tx, from_app_rx) = mpsc::channel::<Vec<u8>>(128);

                        tokio::spawn(async move {
                            let (mut rd, mut wr) = tokio::io::split(bridge_stream);
                            let reader = tokio::spawn(async move {
                                let mut buf = vec![0u8; 32768];
                                loop {
                                    match rd.read(&mut buf).await {
                                        Ok(0) | Err(_) => break,
                                        Ok(n) => {
                                            if from_app_tx.send(buf[..n].to_vec()).await.is_err() {
                                                break;
                                            }
                                        }
                                    }
                                }
                            });
                            let writer = tokio::spawn(async move {
                                while let Some(data) = to_app_rx.recv().await {
                                    if wr.write_all(&data).await.is_err() {
                                        break;
                                    }
                                }
                                let _ = wr.shutdown().await;
                            });
                            let _ = tokio::join!(reader, writer);
                        });

                        tcp_bridges.push(TcpBridge {
                            handle,
                            local_port,
                            from_app: from_app_rx,
                            to_app: to_app_tx,
                            pending_write: Vec::new(),
                            pending_read: Vec::new(),
                            connect_reply: Some(reply),
                            client_stream: Some(client_stream),
                            app_closed_write: false,
                            created_at: Instant::now(),
                        });
                    }

                    TunnelCommand::ResolveDns { host, reply } => {
                        let rx_meta = vec![udp::PacketMetadata::EMPTY; 4];
                        let tx_meta = vec![udp::PacketMetadata::EMPTY; 4];
                        let rx_buf = udp::PacketBuffer::new(rx_meta, vec![0u8; 2048]);
                        let tx_buf = udp::PacketBuffer::new(tx_meta, vec![0u8; 2048]);
                        let mut sock = udp::Socket::new(rx_buf, tx_buf);

                        let local_port = alloc_ephemeral_port(&mut next_ephemeral_port, &tcp_bridges, &dns_queries);

                        if sock.bind(local_port).is_err() {
                            let _ = reply.send(Err(anyhow!("failed to bind udp dns socket")));
                            continue;
                        }

                        let tx_id = next_dns_id;
                        next_dns_id = next_dns_id.wrapping_add(1);
                        let query = build_dns_query(tx_id, &host);
                        let cf_dns = IpEndpoint::new(IpAddress::Ipv4(Ipv4Address::new(1, 1, 1, 1)), 53);
                        if sock.send_slice(&query, cf_dns).is_err() {
                            let _ = reply.send(Err(anyhow!("failed to queue dns query")));
                            continue;
                        }

                        let handle = sockets.add(sock);
                        let now = Instant::now();
                        dns_queries.push(DnsQuery {
                            handle,
                            local_port,
                            tx_id,
                            query_bytes: query,
                            attempts: 1,
                            last_sent: now,
                            reply,
                            created_at: now,
                        });
                    }
                }
            }

            _ = tick_wg.tick() => {
                match tunn.update_timers(&mut wg_out) {
                    TunnResult::WriteToNetwork(pkt) => {
                        let _ = send_wg_packet(&udp, pkt, reserved).await;
                        if last_tx_since_rx.is_none() {
                            last_tx_since_rx = Some(Instant::now());
                        }
                    }
                    TunnResult::Err(e) => {
                        debug!("WireGuard timer err: {:?}", e);
                    }
                    _ => {}
                }

                // Self-healing: if we've been transmitting for >18s with zero UDP packets back
                // (e.g. NAT timeout / sleep-wake / endpoint hiccup), transparently reconnect WARP
                let stalled = last_tx_since_rx
                    .map(|t| t.elapsed() > Duration::from_secs(18))
                    .unwrap_or(false)
                    && last_rx_from_warp.elapsed() > Duration::from_secs(18);

                if stalled {
                    warn!(
                        "WARP endpoint {} appears stalled (no RX for 18s); reconnecting...",
                        current_endpoint
                    );
                    if let Ok((new_udp, new_ep, new_tunn)) =
                        connect_best_endpoint(secret_bytes, peer_pub, reserved, &candidates).await
                    {
                        info!("WARP tunnel reconnected on {}", new_ep);
                        udp = new_udp;
                        current_endpoint = new_ep;
                        tunn = new_tunn;
                        last_rx_from_warp = Instant::now();
                        last_tx_since_rx = None;
                    } else {
                        last_tx_since_rx = Some(Instant::now());
                    }
                }
            }

            _ = tokio::time::sleep(poll_wait) => {}
        }

        // Poll smoltcp interface
        let ts = now_smol(start_time);
        iface.poll(ts, &mut device, &mut sockets);

        // Process DNS responses + automatic UDP retry (1.1.1.1 / 1.0.0.1)
        let mut i = 0;
        while i < dns_queries.len() {
            let handle = dns_queries[i].handle;
            let tx_id = dns_queries[i].tx_id;
            let expired = dns_queries[i].created_at.elapsed() > Duration::from_secs(7);

            let mut resolved: Option<Result<Ipv4Addr>> = None;
            {
                let sock = sockets.get_mut::<udp::Socket>(handle);
                if sock.can_recv() {
                    if let Ok((data, _meta)) = sock.recv() {
                        if let Some(ip) = parse_dns_response(tx_id, data) {
                            resolved = Some(Ok(ip));
                        }
                    }
                } else if dns_queries[i].last_sent.elapsed() > Duration::from_millis(1200)
                    && dns_queries[i].attempts < 4
                {
                    let dns_ip = if dns_queries[i].attempts % 2 == 1 {
                        Ipv4Address::new(1, 0, 0, 1)
                    } else {
                        Ipv4Address::new(1, 1, 1, 1)
                    };
                    let ep = IpEndpoint::new(IpAddress::Ipv4(dns_ip), 53);
                    let _ = sock.send_slice(&dns_queries[i].query_bytes, ep);
                    dns_queries[i].attempts += 1;
                    dns_queries[i].last_sent = Instant::now();
                }
            }

            if let Some(res) = resolved {
                let q = dns_queries.swap_remove(i);
                sockets.remove(q.handle);
                let _ = q.reply.send(res);
            } else if expired {
                let q = dns_queries.swap_remove(i);
                sockets.remove(q.handle);
                let _ = q.reply.send(Err(anyhow!("DNS query timed out")));
            } else {
                i += 1;
            }
        }

        // Process TCP bridges with proper flow-control backpressure (never drop on channel Full!)
        let mut j = 0;
        while j < tcp_bridges.len() {
            let remove = {
                let bridge = &mut tcp_bridges[j];
                let sock = sockets.get_mut::<tcp::Socket>(bridge.handle);

                if sock.may_send() && sock.may_recv() {
                    if let Some(reply) = bridge.connect_reply.take() {
                        if let Some(stream) = bridge.client_stream.take() {
                            let _ = reply.send(Ok(stream));
                        }
                    }
                }

                // Flush any unsent read buffer first
                if !bridge.pending_read.is_empty() {
                    let buf = std::mem::take(&mut bridge.pending_read);
                    match bridge.to_app.try_send(buf) {
                        Ok(()) => {}
                        Err(TrySendError::Full(unsent)) => {
                            bridge.pending_read = unsent;
                        }
                        Err(TrySendError::Closed(_)) => {
                            sock.close();
                        }
                    }
                }

                // Read multiple chunks from smoltcp -> app while channel has room
                if bridge.pending_read.is_empty() {
                    for _ in 0..8 {
                        if !sock.can_recv() || bridge.to_app.capacity() == 0 {
                            break;
                        }
                        let mut tmp = vec![0u8; 32768];
                        match sock.recv_slice(&mut tmp) {
                            Ok(n) if n > 0 => {
                                tmp.truncate(n);
                                match bridge.to_app.try_send(tmp) {
                                    Ok(()) => {}
                                    Err(TrySendError::Full(unsent)) => {
                                        bridge.pending_read = unsent;
                                        break;
                                    }
                                    Err(TrySendError::Closed(_)) => {
                                        sock.close();
                                        break;
                                    }
                                }
                            }
                            _ => break,
                        }
                    }
                }

                // Drain multiple chunks from app -> smoltcp while send buffer has room
                for _ in 0..8 {
                    if bridge.pending_write.is_empty() && !bridge.app_closed_write {
                        match bridge.from_app.try_recv() {
                            Ok(data) => bridge.pending_write = data,
                            Err(mpsc::error::TryRecvError::Disconnected) => {
                                bridge.app_closed_write = true;
                                break;
                            }
                            Err(mpsc::error::TryRecvError::Empty) => break,
                        }
                    }

                    if !bridge.pending_write.is_empty() && sock.can_send() {
                        match sock.send_slice(&bridge.pending_write) {
                            Ok(n) if n > 0 => {
                                bridge.pending_write.drain(..n);
                            }
                            _ => break,
                        }
                    } else {
                        break;
                    }
                }

                if bridge.app_closed_write && bridge.pending_write.is_empty() && sock.may_send() {
                    sock.close();
                }

                let connect_timed_out =
                    bridge.connect_reply.is_some() && bridge.created_at.elapsed() > Duration::from_secs(10);
                let is_closed = matches!(sock.state(), tcp::State::Closed | tcp::State::TimeWait);

                if connect_timed_out {
                    if let Some(reply) = bridge.connect_reply.take() {
                        let _ = reply.send(Err(anyhow!("TCP handshake timed out")));
                    }
                    true
                } else if is_closed {
                    if let Some(reply) = bridge.connect_reply.take() {
                        let _ = reply.send(Err(anyhow!("TCP connection refused/closed")));
                    }
                    true
                } else {
                    false
                }
            };

            if remove {
                let b = tcp_bridges.swap_remove(j);
                sockets.remove(b.handle);
            } else {
                j += 1;
            }
        }

        // Poll once more to flush newly queued packets
        iface.poll(now_smol(start_time), &mut device, &mut sockets);

        // Encrypt & send all outgoing IP packets through WireGuard
        while let Some(ip_pkt) = device.tx_queue.pop_front() {
            match tunn.encapsulate(&ip_pkt, &mut wg_out) {
                TunnResult::WriteToNetwork(pkt) => {
                    let _ = send_wg_packet(&udp, pkt, reserved).await;
                    if last_tx_since_rx.is_none() {
                        last_tx_since_rx = Some(Instant::now());
                    }
                }
                TunnResult::Err(e) => {
                    debug!("WireGuard encapsulate err: {:?}", e);
                }
                _ => {}
            }
        }
    }

    Ok(())
}

fn build_dns_query(tx_id: u16, host: &str) -> Vec<u8> {
    let mut pkt = Vec::with_capacity(64);
    pkt.extend_from_slice(&tx_id.to_be_bytes());
    pkt.extend_from_slice(&[0x01, 0x00]); // Standard query, recursion desired
    pkt.extend_from_slice(&[0x00, 0x01]); // QDCOUNT = 1
    pkt.extend_from_slice(&[0x00, 0x00, 0x00, 0x00, 0x00, 0x00]);

    for label in host.trim_end_matches('.').split('.') {
        let bytes = label.as_bytes();
        pkt.push(bytes.len() as u8);
        pkt.extend_from_slice(bytes);
    }
    pkt.push(0x00);
    pkt.extend_from_slice(&[0x00, 0x01]); // QTYPE = A
    pkt.extend_from_slice(&[0x00, 0x01]); // QCLASS = IN
    pkt
}

fn parse_dns_response(expected_tx_id: u16, data: &[u8]) -> Option<Ipv4Addr> {
    if data.len() < 12 {
        return None;
    }
    let tx_id = u16::from_be_bytes([data[0], data[1]]);
    if tx_id != expected_tx_id {
        return None;
    }
    let qdcount = u16::from_be_bytes([data[4], data[5]]);
    let ancount = u16::from_be_bytes([data[6], data[7]]);
    if ancount == 0 {
        return None;
    }

    let mut pos = 12;
    for _ in 0..qdcount {
        pos = skip_dns_name(data, pos)?;
        pos += 4;
        if pos > data.len() {
            return None;
        }
    }

    for _ in 0..ancount {
        pos = skip_dns_name(data, pos)?;
        if pos + 10 > data.len() {
            return None;
        }
        let rtype = u16::from_be_bytes([data[pos], data[pos + 1]]);
        let rdlength = u16::from_be_bytes([data[pos + 8], data[pos + 9]]) as usize;
        pos += 10;
        if pos + rdlength > data.len() {
            return None;
        }
        if rtype == 1 && rdlength == 4 {
            return Some(Ipv4Addr::new(
                data[pos],
                data[pos + 1],
                data[pos + 2],
                data[pos + 3],
            ));
        }
        pos += rdlength;
    }
    None
}

fn skip_dns_name(data: &[u8], mut pos: usize) -> Option<usize> {
    loop {
        if pos >= data.len() {
            return None;
        }
        let len = data[pos];
        if len == 0 {
            return Some(pos + 1);
        }
        if (len & 0xC0) == 0xC0 {
            return Some(pos + 2);
        }
        pos += 1 + (len as usize);
    }
}
