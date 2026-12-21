//! A WARP endpoint on this machine, with a DNS server and a web server behind
//! it, so the whole tunnel can be tested without a network.

use super::device::Queues;
use super::dns;
use super::link::{Link, MAX_DATAGRAM};
use crate::identity::WarpIdentity;
use boringtun::x25519::{PublicKey, StaticSecret};
use smoltcp::iface::{Config, Interface, SocketSet};
use smoltcp::socket::{tcp, udp};
use smoltcp::time::Instant as StackInstant;
use smoltcp::wire::{HardwareAddress, IpCidr};
use std::net::{Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;
use tokio::task::JoinHandle;

/// How much the web server on port 80 answers to anything, before closing.
pub const BODY: usize = 1_000_000;

const CLIENT_KEY: [u8; 32] = [1; 32];
const SERVER_KEY: [u8; 32] = [2; 32];
const SERVER_IP: Ipv4Addr = Ipv4Addr::new(198, 51, 100, 1);

/// The client's and the server's identities. Each is the other's peer.
pub fn identities(endpoints: Vec<SocketAddr>) -> (WarpIdentity, WarpIdentity) {
    let identity = |secret, peer: [u8; 32], endpoints| WarpIdentity {
        secret,
        peer: PublicKey::from(&StaticSecret::from(peer)),
        reserved: [7, 8, 9],
        local_ip: Ipv4Addr::new(172, 16, 0, 2),
        endpoints,
    };
    (
        identity(CLIENT_KEY, SERVER_KEY, endpoints),
        identity(SERVER_KEY, CLIENT_KEY, vec![]),
    )
}

/// Stops answering when dropped.
pub struct FakeWarp {
    address: SocketAddr,
    server: JoinHandle<()>,
}

impl FakeWarp {
    pub async fn start() -> Self {
        let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        Self {
            address: udp.local_addr().unwrap(),
            server: tokio::spawn(serve(udp)),
        }
    }

    pub fn identity(&self) -> WarpIdentity {
        identities(vec![self.address]).0
    }
}

impl Drop for FakeWarp {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn serve(socket: UdpSocket) {
    let mut link = Link::new(&identities(vec![]).1);
    let mut client = None;

    let started_at = Instant::now();
    let mut device = Queues::default();
    let mut interface = Interface::new(
        Config::new(HardwareAddress::Ip),
        &mut device,
        StackInstant::ZERO,
    );
    interface.update_ip_addrs(|a| a.push(IpCidr::new(SERVER_IP.into(), 32)).unwrap());
    let routes = interface.routes_mut();
    routes.add_default_ipv4_route(SERVER_IP).unwrap();
    // Accept packets for any address, as a router to the internet would
    interface.set_any_ip(true);

    let mut sockets = SocketSet::new(vec![]);
    let mut names = dns::Lookup::socket();
    names.bind(53).unwrap();
    let names = sockets.add(names);
    let buffer = || tcp::SocketBuffer::new(vec![0; 65_536]);
    let mut web = tcp::Socket::new(buffer(), buffer());
    web.listen(80).unwrap();
    let web = sockets.add(web);
    let mut sent = None;

    let mut datagram = vec![0; MAX_DATAGRAM];
    loop {
        let wait = Duration::from_millis(1);
        let received = tokio::time::timeout(wait, socket.recv_from(&mut datagram)).await;
        if let Ok(Ok((n, from))) = received {
            assert_eq!(datagram[1..4], [7, 8, 9], "datagram isn't marked for WARP");
            client = Some(from);
            let mut replies = vec![];
            let packet = link.open(&mut datagram[..n], &mut replies, Instant::now());
            device.incoming.extend(packet);
            for reply in replies {
                let _ = socket.send_to(&reply, from).await;
            }
        }

        let now = StackInstant::from_micros(started_at.elapsed().as_micros() as i64);
        interface.poll(now, &mut device, &mut sockets);

        let names = sockets.get_mut::<udp::Socket>(names);
        if let Ok((query, from)) = names.recv() {
            let known = query.windows(3).any(|w| w == b"big");
            let response = dns::answer(query, known.then_some(Ipv4Addr::new(10, 1, 1, 1)));
            names.send_slice(&response, from).unwrap();
        }

        let web = sockets.get_mut::<tcp::Socket>(web);
        if web.can_recv() {
            web.recv(|request| (request.len(), ())).unwrap();
            sent = Some(0);
        }
        if let Some(at) = &mut sent {
            while *at < BODY && web.can_send() {
                *at += web
                    .send(|space| {
                        let n = space.len().min(BODY - *at);
                        for (i, byte) in space[..n].iter_mut().enumerate() {
                            *byte = (*at + i) as u8;
                        }
                        (n, n)
                    })
                    .unwrap();
            }
            if *at == BODY {
                web.close();
                sent = None;
            }
        }

        interface.poll(now, &mut device, &mut sockets);
        while let Some(packet) = device.outgoing.pop_front() {
            if let (Some(sealed), Some(client)) = (link.seal(&packet, Instant::now()), client) {
                let _ = socket.send_to(sealed, client).await;
            }
        }
    }
}
