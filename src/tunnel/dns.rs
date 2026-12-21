//! Looking up one IPv4 address: the DNS messages, retries and giving up.

use anyhow::{anyhow, bail, Result};
use smoltcp::socket::udp;
use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

const SERVERS: [Ipv4Addr; 2] = [Ipv4Addr::new(1, 1, 1, 1), Ipv4Addr::new(1, 0, 0, 1)];
const PORT: u16 = 53;
const RETRY_AFTER: Duration = Duration::from_millis(1200);
const MAX_ATTEMPTS: usize = 4;
const GIVE_UP_AFTER: Duration = Duration::from_secs(7);

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Address {
    pub ip: Ipv4Addr,
    pub ttl: Duration,
}

pub struct Lookup {
    id: u16,
    query: Vec<u8>,
    attempts: usize,
    sent_at: Instant,
    started_at: Instant,
}

impl Lookup {
    pub fn new(id: u16, host: &str, now: Instant) -> Result<Self> {
        Ok(Self {
            id,
            query: build_query(id, host)?,
            attempts: 0,
            sent_at: now,
            started_at: now,
        })
    }

    pub fn socket() -> udp::Socket<'static> {
        let buffer = || udp::PacketBuffer::new(vec![udp::PacketMetadata::EMPTY; 4], vec![0; 2048]);
        udp::Socket::new(buffer(), buffer())
    }

    /// Moves the lookup along. Returns its outcome once there is one.
    pub fn step(&mut self, socket: &mut udp::Socket, now: Instant) -> Option<Result<Address>> {
        let mut try_next_server = self.attempts == 0;
        while let Ok((message, _)) = socket.recv() {
            match parse_response(self.id, message) {
                Some(Response::Address(address)) => return Some(Ok(address)),
                Some(Response::NoAddress) => return Some(Err(anyhow!("host has no address"))),
                Some(Response::ServerFailed) => try_next_server = true,
                None => {}
            }
        }
        if now.duration_since(self.started_at) > GIVE_UP_AFTER {
            return Some(Err(anyhow!("DNS lookup timed out")));
        }
        if self.attempts == MAX_ATTEMPTS {
            return try_next_server.then(|| Err(anyhow!("DNS servers failed")));
        }
        if try_next_server || now.duration_since(self.sent_at) > RETRY_AFTER {
            let server = SERVERS[self.attempts % SERVERS.len()];
            let _ = socket.send_slice(&self.query, (server, PORT));
            self.attempts += 1;
            self.sent_at = now;
        }
        None
    }
}

fn build_query(id: u16, host: &str) -> Result<Vec<u8>> {
    let mut query = Vec::with_capacity(host.len() + 18);
    query.extend(id.to_be_bytes());
    // Recursion desired, one question
    query.extend([1, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
    for label in host.trim_end_matches('.').split('.') {
        if label.is_empty() || label.len() > 63 {
            bail!("invalid host name");
        }
        query.push(label.len() as u8);
        query.extend(label.as_bytes());
    }
    // End of name, type A, class IN
    query.extend([0, 0, 1, 0, 1]);
    if query.len() > 12 + 255 + 4 {
        bail!("invalid host name");
    }
    Ok(query)
}

#[derive(Debug, PartialEq)]
enum Response {
    Address(Address),
    /// The name doesn't exist, or exists without an IPv4 address.
    NoAddress,
    ServerFailed,
}

/// `None` when this isn't a readable response to query `id`.
fn parse_response(id: u16, message: &[u8]) -> Option<Response> {
    const IS_RESPONSE: u8 = 0x80;
    if u16_at(message, 0)? != id || message.get(2)? & IS_RESPONSE == 0 {
        return None;
    }
    match message.get(3)? & 0x0F {
        0 => {}
        3 => return Some(Response::NoAddress),
        _ => return Some(Response::ServerFailed),
    }

    let (questions, answers) = (u16_at(message, 4)?, u16_at(message, 6)?);
    let mut at = 12;
    for _ in 0..questions {
        at = skip_name(message, at)? + 4;
    }
    for _ in 0..answers {
        at = skip_name(message, at)?;
        let kind = u16_at(message, at)?;
        let ttl = message.get(at + 4..at + 8)?.try_into().ok()?;
        let len = u16_at(message, at + 8)? as usize;
        let data = message.get(at + 10..at + 10 + len)?;
        if kind == 1 {
            return Some(Response::Address(Address {
                ip: Ipv4Addr::from(<[u8; 4]>::try_from(data).ok()?),
                ttl: Duration::from_secs(u32::from_be_bytes(ttl).into()),
            }));
        }
        at += 10 + len;
    }
    Some(Response::NoAddress)
}

fn u16_at(message: &[u8], at: usize) -> Option<u16> {
    let bytes = message.get(at..at + 2)?.try_into().ok()?;
    Some(u16::from_be_bytes(bytes))
}

fn skip_name(message: &[u8], mut at: usize) -> Option<usize> {
    loop {
        match *message.get(at)? {
            0 => return Some(at + 1),
            pointer if pointer & 0xC0 == 0xC0 => return Some(at + 2),
            len => at += 1 + len as usize,
        }
    }
}

/// Answers `query` the way a server would. No `ip` means no such name.
#[cfg(test)]
pub fn answer(query: &[u8], ip: Option<Ipv4Addr>) -> Vec<u8> {
    let mut response = query.to_vec();
    response[2] = 0x81;
    response[3] = if ip.is_some() { 0 } else { 3 };
    if let Some(ip) = ip {
        response[7] = 2;
        // A CNAME first, as CDNs do, then the address
        response.extend([0xC0, 12, 0, 5, 0, 1, 0, 0, 0, 60, 0, 2, 0xC0, 12]);
        response.extend([0xC0, 12, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4]);
        response.extend(ip.octets());
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    const IP: Ipv4Addr = Ipv4Addr::new(104, 244, 42, 1);

    #[test]
    fn finds_the_address_after_a_cname() {
        let query = build_query(7, "x.com").unwrap();
        assert_eq!(
            parse_response(7, &answer(&query, Some(IP))),
            Some(Response::Address(Address {
                ip: IP,
                ttl: Duration::from_secs(60)
            }))
        );
    }

    #[test]
    fn a_missing_name_is_final() {
        let query = build_query(7, "none.test").unwrap();
        let mut response = answer(&query, None);
        assert_eq!(parse_response(7, &response), Some(Response::NoAddress));
        // The name exists, but has no IPv4 address
        response[3] = 0;
        assert_eq!(parse_response(7, &response), Some(Response::NoAddress));
    }

    #[test]
    fn other_messages_are_ignored() {
        let query = build_query(7, "x.com").unwrap();
        let response = answer(&query, Some(IP));
        assert_eq!(parse_response(8, &response), None);
        assert_eq!(parse_response(7, &query), None);
        for len in 0..response.len() {
            assert_eq!(parse_response(7, &response[..len]), None);
        }
    }

    #[test]
    fn a_failing_server_is_not_final() {
        let mut response = answer(&build_query(7, "x.com").unwrap(), None);
        response[3] = 2;
        assert_eq!(parse_response(7, &response), Some(Response::ServerFailed));
    }

    #[test]
    fn impossible_names_are_rejected() {
        for host in ["", "a..b", &"a".repeat(64), &"a.".repeat(200)] {
            assert!(build_query(1, host).is_err(), "{host}");
        }
    }

    #[test]
    fn retries_then_gives_up() {
        let start = Instant::now();
        let mut socket = Lookup::socket();
        socket.bind(5000).unwrap();
        let mut lookup = Lookup::new(1, "x.com", start).unwrap();
        for (elapsed, attempts) in [
            (Duration::ZERO, 1),
            (Duration::ZERO, 1),
            (RETRY_AFTER * 2, 2),
        ] {
            assert!(lookup.step(&mut socket, start + elapsed).is_none());
            assert_eq!(lookup.attempts, attempts);
        }
        let outcome = lookup.step(&mut socket, start + GIVE_UP_AFTER * 2);
        assert!(outcome.unwrap().is_err());
    }
}
