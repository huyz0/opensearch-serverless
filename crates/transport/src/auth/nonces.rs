//! The replay cache: each nonce accepted, kept until its signed timestamp
//! leaves the window, as a fixed-size entry (ADR 0016 decision 6).

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashSet};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};

use sha2::{Digest, Sha256};

use super::AuthConfig;

/// The most bytes one remembered nonce costs: its 16-byte key plus a
/// control byte, in up to three table slots a nonce (a table at seven
/// eighths full doubles), and its expiry entry (32 bytes, `u128` aligned)
/// in the heap, whose buffer may double too. What the cache can hold is
/// this times its capacity, at worst.
pub const BYTES_PER_NONCE: usize =
    3 * (std::mem::size_of::<u128>() + 1) + 2 * std::mem::size_of::<Reverse<(i64, u128)>>();

/// A (sender, nonce) pair as 16 bytes: the first half of their SHA-256, so
/// any sender or nonce length takes the same room, and two pairs share a
/// key with odds of one in 2^64 for every 2^32 held.
fn key(sender: &str, nonce: &str) -> u128 {
    let digest = Sha256::new()
        .chain_update(sender.as_bytes())
        .chain_update([0])
        .chain_update(nonce.as_bytes())
        .finalize();
    let mut half = [0u8; 16];
    half.copy_from_slice(digest.get(..16).unwrap_or(&[0; 16]));
    u128::from_le_bytes(half)
}

/// Nonces accepted, each kept until its signed timestamp leaves the window.
/// A full cache refuses new frames rather than evict a nonce that could
/// still be replayed.
pub(super) struct NonceCache {
    table: HashSet<u128>,
    expirations: BinaryHeap<Reverse<(i64, u128)>>,
    capacity: usize,
}

impl NonceCache {
    pub(super) fn new(capacity: usize) -> Self {
        Self {
            // ALLOC: grows to the replay capacity at most.
            table: HashSet::new(),
            // ALLOC: as above.
            expirations: BinaryHeap::new(),
            capacity,
        }
    }

    /// Remembers `sender`'s `nonce`, signed at `timestamp`, until `window`
    /// after it.
    pub(super) fn remember(
        &mut self,
        (sender, nonce): (&str, &str),
        timestamp: i64,
        now: i64,
        window: i64,
    ) -> Remembered {
        while self
            .expirations
            .peek()
            .is_some_and(|Reverse((expires, _))| *expires < now)
        {
            if let Some(Reverse((_, old))) = self.expirations.pop() {
                self.table.remove(&old);
            }
        }
        let Some(expires) = timestamp.checked_add(window) else {
            return Remembered::Refused;
        };
        let nonce = key(sender, nonce);
        if expires < now || self.table.contains(&nonce) {
            return Remembered::Refused;
        }
        if self.table.len() >= self.capacity {
            return Remembered::Full;
        }
        self.table.insert(nonce);
        self.expirations.push(Reverse((expires, nonce)));
        Remembered::Fresh
    }
}

/// What remembering a nonce found.
pub(super) enum Remembered {
    /// Unseen, and now remembered.
    Fresh,
    /// Seen already, or its expiry is past or overflows.
    Refused,
    /// Unseen, but the cache holds as many as it may.
    Full,
}

/// Requests refused because the cache was full, counted, and logged at
/// most once a window: every signed request is refused until nonces expire.
pub(super) struct FullCache {
    refused: AtomicU64,
    /// When it was last logged, by the plane's clock.
    logged: AtomicI64,
}

impl Default for FullCache {
    fn default() -> Self {
        Self {
            refused: AtomicU64::new(0),
            logged: AtomicI64::new(i64::MIN),
        }
    }
}

impl FullCache {
    /// Requests refused so far.
    pub(super) fn count(&self) -> u64 {
        self.refused.load(Ordering::Relaxed)
    }

    /// Counts one refusal at `now`.
    pub(super) fn refused(&self, now: i64, config: &AuthConfig) {
        let refused = self
            .refused
            .fetch_add(1, Ordering::Relaxed)
            .saturating_add(1);
        let last = self.logged.load(Ordering::Relaxed);
        if log_due(last, now, config.window_millis)
            && self
                .logged
                .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        {
            oss_obs::warn!(
                "transport replay cache full: refusing signed requests until nonces expire",
                capacity = config.replay_capacity,
                window_millis = config.window_millis,
                refused_total = refused
            );
        }
    }
}

/// Whether a full cache last logged at `last` is logged again at `now`:
/// once a window.
fn log_due(last: i64, now: i64, window: i64) -> bool {
    now.saturating_sub(last) >= window
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_nonce_costs_at_most_115_bytes() {
        assert_eq!(BYTES_PER_NONCE, 115);
    }

    #[test]
    fn a_pair_is_told_apart_by_sender_and_nonce_and_whatever_their_length() {
        let mut cache = NonceCache::new(8);
        let fresh = |r: Remembered| matches!(r, Remembered::Fresh);
        assert!(fresh(cache.remember(("s/1", "ab"), 0, 0, 10)));
        assert!(!fresh(cache.remember(("s/1", "ab"), 0, 0, 10)));
        assert!(fresh(cache.remember(("s/2", "ab"), 0, 0, 10)));
        // The separator keeps "s/1" + "0ab" apart from "s/10" + "ab".
        assert!(fresh(cache.remember(("s/1", "0ab"), 0, 0, 10)));
        assert!(fresh(cache.remember(("s/10", "ab"), 0, 0, 10)));
        let long = "f".repeat(4_096);
        assert!(fresh(cache.remember(("s/1", &long), 0, 0, 10)));
        assert!(!fresh(cache.remember(("s/1", &long), 0, 0, 10)));
        assert_ne!(key("a", "b"), key("ab", ""));
    }

    #[test]
    fn a_full_cache_is_logged_first_then_once_a_window() {
        assert!(log_due(i64::MIN, 0, 60_000));
        assert!(!log_due(1_000, 60_999, 60_000));
        assert!(log_due(1_000, 61_000, 60_000));
    }

    #[test]
    fn each_refusal_is_counted() {
        let full = FullCache::default();
        let config = AuthConfig {
            identity: "r/1".into(),
            window_millis: 10,
            replay_capacity: 1,
        };
        for (n, now) in [0_i64, 1, 20].into_iter().enumerate() {
            full.refused(now, &config);
            assert_eq!(full.count(), n as u64 + 1);
        }
        assert_eq!(full.logged.load(Ordering::Relaxed), 20);
    }
}
