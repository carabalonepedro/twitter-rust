//! The WireGuard link to one WARP endpoint. It turns IP packets into datagrams
//! and back, and knows when the endpoint has gone quiet. It does no I/O.

use crate::identity::WarpIdentity;
use boringtun::noise::{Tunn, TunnResult};
use boringtun::x25519::StaticSecret;
use std::time::{Duration, Instant};
use tracing::debug;

pub const MAX_DATAGRAM: usize = 2048;

/// How long an endpoint may stay silent after we send it something.
pub const STALLED_AFTER: Duration = if cfg!(test) {
    Duration::from_millis(1500)
} else {
    Duration::from_secs(18)
};

/// Silence alone proves nothing: WARP does not acknowledge data, and nobody
/// answers the packet that resets a connection. It does answer handshakes, so
/// after this much silence we ask with one, and ask again until it stalls.
const PROBE_AFTER: Duration = STALLED_AFTER.checked_div(2).unwrap();
const PROBE_EVERY: Duration = STALLED_AFTER.checked_div(9).unwrap();

const KEEPALIVE_SECONDS: u16 = 20;
/// The size of a data packet with nothing in it. No answer is owed for one.
const KEEPALIVE_LEN: usize = 32;

pub struct Link {
    tunn: Tunn,
    reserved: [u8; 3],
    awaiting_answer_since: Option<Instant>,
    last_probe: Option<Instant>,
    sealed: Vec<u8>,
    opened: Vec<u8>,
}

impl Link {
    pub fn new(identity: &WarpIdentity) -> Self {
        Self {
            tunn: Tunn::new(
                StaticSecret::from(identity.secret),
                identity.peer,
                None,
                Some(KEEPALIVE_SECONDS),
                0,
                None,
            ),
            reserved: identity.reserved,
            awaiting_answer_since: None,
            last_probe: None,
            sealed: vec![0; MAX_DATAGRAM],
            opened: vec![0; MAX_DATAGRAM],
        }
    }

    /// A datagram that asks the endpoint for a session.
    pub fn handshake(&mut self, now: Instant) -> Option<&[u8]> {
        let result = self
            .tunn
            .format_handshake_initiation(&mut self.sealed, true);
        outgoing(result, self.reserved, &mut self.awaiting_answer_since, now)
    }

    pub fn has_session(&self) -> bool {
        self.tunn.time_since_last_handshake().is_some()
    }

    /// Encrypts an IP packet. Without a session the packet is held, and what
    /// comes back, if anything, is a handshake.
    pub fn seal(&mut self, packet: &[u8], now: Instant) -> Option<&[u8]> {
        let result = self.tunn.encapsulate(packet, &mut self.sealed);
        outgoing(result, self.reserved, &mut self.awaiting_answer_since, now)
    }

    /// Takes in a datagram. Returns the IP packet it carried, and appends to
    /// `replies` the datagrams that must be sent because of it.
    pub fn open(
        &mut self,
        datagram: &mut [u8],
        replies: &mut Vec<Vec<u8>>,
        now: Instant,
    ) -> Option<Vec<u8>> {
        // WARP marks these bytes; WireGuard requires zeros
        datagram.get_mut(1..4)?.fill(0);
        let mut result = self.tunn.decapsulate(None, datagram, &mut self.opened);
        if !matches!(result, TunnResult::Err(_)) {
            self.awaiting_answer_since = None;
            self.last_probe = None;
        }
        loop {
            match result {
                TunnResult::WriteToNetwork(_) => {
                    let reply =
                        outgoing(result, self.reserved, &mut self.awaiting_answer_since, now);
                    replies.extend(reply.map(<[u8]>::to_vec));
                    // An empty datagram asks for the next held packet
                    result = self.tunn.decapsulate(None, &[], &mut self.opened);
                }
                TunnResult::WriteToTunnelV4(packet, _) => return Some(packet.to_vec()),
                TunnResult::WriteToTunnelV6(..) | TunnResult::Done => return None,
                TunnResult::Err(e) => {
                    debug!("WireGuard could not open a datagram: {:?}", e);
                    return None;
                }
            }
        }
    }

    /// Call a few times per second. Keeps the session fresh, and asks a silent
    /// endpoint whether it is still there.
    pub fn tick(&mut self, now: Instant) -> Option<&[u8]> {
        if self.should_probe(now) {
            self.last_probe = Some(now);
            return self.handshake(now);
        }
        let result = self.tunn.update_timers(&mut self.sealed);
        outgoing(result, self.reserved, &mut self.awaiting_answer_since, now)
    }

    fn should_probe(&self, now: Instant) -> bool {
        let passed = |since: Option<Instant>, limit| {
            since.map(|since| now.saturating_duration_since(since) >= limit)
        };
        passed(self.awaiting_answer_since, PROBE_AFTER) == Some(true)
            && passed(self.last_probe, PROBE_EVERY) != Some(false)
    }

    pub fn is_stalled(&self, now: Instant) -> bool {
        self.awaiting_answer_since
            .is_some_and(|since| now.saturating_duration_since(since) > STALLED_AFTER)
    }
}

/// Marks a datagram for WARP and notes whether an answer is now owed.
fn outgoing<'a>(
    result: TunnResult<'a>,
    reserved: [u8; 3],
    awaiting_answer_since: &mut Option<Instant>,
    now: Instant,
) -> Option<&'a [u8]> {
    match result {
        TunnResult::WriteToNetwork(datagram) => {
            if datagram.len() != KEEPALIVE_LEN {
                awaiting_answer_since.get_or_insert(now);
            }
            datagram[1..4].copy_from_slice(&reserved);
            Some(datagram)
        }
        TunnResult::Err(e) => {
            debug!("WireGuard: {:?}", e);
            None
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tunnel::fake_warp;

    /// Two links that trust each other, with a session between them.
    fn connected(now: Instant) -> (Link, Link) {
        let (ours, theirs) = fake_warp::identities(vec![]);
        let (mut near, mut far) = (Link::new(&ours), Link::new(&theirs));
        let mut hello = near.handshake(now).unwrap().to_vec();
        let mut replies = vec![];
        assert_eq!(far.open(&mut hello, &mut replies, now), None);
        let mut confirmation = vec![];
        near.open(&mut replies[0], &mut confirmation, now);
        far.open(&mut confirmation[0], &mut vec![], now);
        (near, far)
    }

    fn ip_packet() -> Vec<u8> {
        let mut packet = vec![0; 28];
        packet[0] = 0x45;
        packet[3] = 28;
        packet
    }

    #[test]
    fn carries_packets_and_marks_datagrams() {
        let now = Instant::now();
        let (mut near, mut far) = connected(now);
        assert!(near.has_session());
        let mut datagram = near.seal(&ip_packet(), now).unwrap().to_vec();
        assert_eq!(datagram[1..4], [7, 8, 9]);
        assert_eq!(
            far.open(&mut datagram, &mut vec![], now),
            Some(ip_packet())
        );
    }

    #[test]
    fn a_keepalive_is_not_a_stall() {
        let now = Instant::now();
        let (mut near, _far) = connected(now);
        assert_eq!(near.seal(&[], now).unwrap().len(), KEEPALIVE_LEN);
        assert!(!near.is_stalled(now + STALLED_AFTER * 10));
    }

    #[test]
    fn unanswered_data_is_a_stall_until_something_arrives() {
        let now = Instant::now();
        let (mut near, mut far) = connected(now);
        near.seal(&ip_packet(), now).unwrap();
        let late = now + STALLED_AFTER + Duration::from_millis(1);
        assert!(!near.is_stalled(now));
        assert!(near.is_stalled(late));

        let mut answer = far.seal(&[], late).unwrap().to_vec();
        near.open(&mut answer, &mut vec![], late);
        assert!(!near.is_stalled(late + STALLED_AFTER * 10));
    }

    #[test]
    fn silence_after_data_is_settled_by_a_handshake() {
        let now = Instant::now();
        let (mut near, mut far) = connected(now);
        near.seal(&ip_packet(), now).unwrap();
        assert!(near.tick(now + PROBE_AFTER / 2).is_none());

        // The first question is lost, the second is answered
        let asked = now + PROBE_AFTER;
        assert!(near.tick(asked).is_some());
        assert!(near.tick(asked + PROBE_EVERY / 2).is_none());
        let asked = asked + PROBE_EVERY;
        let mut question = near.tick(asked).unwrap().to_vec();
        let mut answers = vec![];
        far.open(&mut question, &mut answers, asked);
        near.open(&mut answers[0], &mut vec![], asked);

        assert!(!near.is_stalled(now + STALLED_AFTER * 10));
        assert!(near.tick(asked + PROBE_EVERY).is_none());
    }

    #[test]
    fn garbage_is_ignored() {
        let now = Instant::now();
        let (mut near, _far) = connected(now);
        near.seal(&ip_packet(), now).unwrap();
        for garbage in [&mut [][..], &mut [4, 1], &mut [9; 200]] {
            assert_eq!(near.open(garbage, &mut vec![], now), None);
        }
        assert!(near.is_stalled(now + STALLED_AFTER * 2));
    }
}
