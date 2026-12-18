//! The replay cache: each nonce accepted, kept until its signed timestamp
//! leaves the window.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashSet};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};

use super::AuthConfig;

/// Nonces accepted, each kept until its signed timestamp leaves the window.
/// A full cache refuses new frames rather than evict a nonce that could
/// still be replayed.
pub(super) struct NonceCache {
    table: HashSet<String>,
    expirations: BinaryHeap<Reverse<(i64, String)>>,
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

    pub(super) fn remember(
        &mut self,
        nonce: String,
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
        if expires < now || self.table.contains(&nonce) {
            return Remembered::Refused;
        }
        if self.table.len() >= self.capacity {
            return Remembered::Full;
        }
        self.table.insert(nonce.clone());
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
