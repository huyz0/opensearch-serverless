//! The authenticators this node has accepted while they could still be replayed: kept until
//! their time plus the clock skew, at most [`MAX_ENTRIES`].

use std::collections::{HashMap, VecDeque};

use sha2::{Digest as _, Sha256};

use super::Refusal;

/// The most authenticators remembered, about 10 MiB.
pub const MAX_ENTRIES: usize = 262_144;

/// An authenticator's fingerprint.
pub type Seen = [u8; 16];

/// The first 16 bytes of the SHA-256 of an authenticator's ciphertext.
#[must_use]
pub fn fingerprint(cipher: &[u8]) -> Seen {
    let digest = Sha256::digest(cipher);
    let mut out = [0u8; 16];
    out.copy_from_slice(&digest[..16]);
    out
}

/// The cache.
#[derive(Debug, Default)]
pub struct Replay {
    until: HashMap<Seen, i64>,
    order: VecDeque<(Seen, i64)>,
}

impl Replay {
    /// Records `seen`, an authenticator of client time `ctime`, while it could still be
    /// accepted: until `now` passes `ctime + skew`, the edge of the acceptance window included,
    /// under the skew in force at each call. Refused when seen before or when the cache is full.
    ///
    /// # Errors
    ///
    /// A replay, or a full cache.
    pub fn admit(&mut self, seen: Seen, ctime: i64, skew: i64, now: i64) -> Result<(), Refusal> {
        let live = |at: i64| at.saturating_add(skew) >= now;
        while let Some((old, at)) = self.order.front().copied() {
            if live(at) {
                break;
            }
            self.order.pop_front();
            if self.until.get(&old) == Some(&at) {
                self.until.remove(&old);
            }
        }
        if self.until.get(&seen).is_some_and(|at| live(*at)) {
            return Err("the authenticator was used before");
        }
        if self.order.len() >= MAX_ENTRIES {
            return Err("too many logins within the clock skew to check for replays");
        }
        if self.order.is_empty() {
            // ALLOC: the map and queue reserve their full bound once, about 12 MiB, at the first
            // login; never more.
            self.until.reserve(MAX_ENTRIES);
            self.order.reserve(MAX_ENTRIES);
        }
        self.until.insert(seen, ctime);
        self.order.push_back((seen, ctime));
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.order.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // docs/specs/security-parity AC-85
    #[test]
    fn the_replay_cache_keeps_an_authenticator_through_the_window_edge_and_refuses_when_full() {
        let mut r = Replay::default();
        assert!(r.admit([1; 16], 100, 300, 100).is_ok());
        for now in [101, 399, 400] {
            assert_eq!(
                r.admit([1; 16], 100, 300, now),
                Err("the authenticator was used before"),
                "at {now}, still inside ctime + skew"
            );
        }
        assert!(r.admit([1; 16], 100, 300, 401).is_ok(), "past the window");
        // A wider skew keeps entries for the wider window.
        let mut wider = Replay::default();
        assert!(wider.admit([2; 16], 100, 60, 100).is_ok());
        assert!(wider.admit([2; 16], 100, 600, 500).is_err());
        let mut full = Replay::default();
        for i in 0..MAX_ENTRIES {
            let mut seen = [0u8; 16];
            seen[..8].copy_from_slice(&u64::try_from(i).expect("fits").to_be_bytes());
            full.admit(seen, 1000, 300, 1000).expect("room");
        }
        assert_eq!(full.len(), MAX_ENTRIES);
        assert_eq!(
            full.admit([0xff; 16], 1000, 300, 1001),
            Err("too many logins within the clock skew to check for replays")
        );
        assert!(
            full.admit([0xff; 16], 2000, 300, 2000).is_ok(),
            "expired entries make room"
        );
        assert_eq!(full.len(), 1);
    }
}
