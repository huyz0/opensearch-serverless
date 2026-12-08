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
