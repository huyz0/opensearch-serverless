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
    /// Records `seen`, kept until `until`: refused when seen before or when the cache is full.
    ///
    /// # Errors
    ///
    /// A replay, or a full cache.
    pub fn admit(&mut self, seen: Seen, until: i64, now: i64) -> Result<(), Refusal> {
        while let Some((old, at)) = self.order.front().copied() {
            if at > now {
                break;
            }
            self.order.pop_front();
            if self.until.get(&old) == Some(&at) {
                self.until.remove(&old);
            }
        }
        if self.until.get(&seen).is_some_and(|at| *at > now) {
            return Err("the authenticator was used before");
        }
        if self.order.len() >= MAX_ENTRIES {
            return Err("too many logins within the clock skew to check for replays");
        }
        self.until.insert(seen, until);
        // ALLOC: one entry, at most MAX_ENTRIES.
        self.order.push_back((seen, until));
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
    fn the_replay_cache_forgets_after_the_skew_and_refuses_when_full() {
        let mut r = Replay::default();
        assert!(r.admit([1; 16], 100, 0).is_ok());
        assert_eq!(
            r.admit([1; 16], 100, 50),
            Err("the authenticator was used before")
        );
        assert!(
            r.admit([1; 16], 300, 101).is_ok(),
            "expired, so taken again"
        );
        let mut full = Replay::default();
        for i in 0..MAX_ENTRIES {
            let mut seen = [0u8; 16];
            seen[..8].copy_from_slice(&(i as u64).to_be_bytes());
            full.admit(seen, 1000, 0).expect("room");
        }
        assert_eq!(full.len(), MAX_ENTRIES);
        assert_eq!(
            full.admit([0xff; 16], 1000, 1),
            Err("too many logins within the clock skew to check for replays")
        );
        assert!(
            full.admit([0xff; 16], 2000, 1000).is_ok(),
            "expired entries make room"
        );
        assert_eq!(full.len(), 1);
    }
}
