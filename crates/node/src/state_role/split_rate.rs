//! How fast each range this node leads is written, for a split by load
//! (ADR 0908, G2c): a range whose applied index grows at the configured
//! rate or more on several looks in a row is hot, so one burst does not
//! split it and a range that cools stops counting at once.

use std::collections::HashMap;
use std::time::Instant;

/// The looks in a row a range must be written at the rate before it splits.
pub const HOT_LOOKS: u32 = 3;

/// What a range looked like last time.
#[derive(Debug, Clone, Copy)]
struct Seen {
    applied: u64,
    at: Instant,
    streak: u32,
}

/// The last look at each range.
#[derive(Debug, Default)]
pub struct Rates {
    seen: HashMap<u64, Seen>,
}

impl Rates {
    /// Notes range `id` at applied index `applied` at `now`; whether it was
    /// applied at `per_sec` entries a second or more since each of the last
    /// [`HOT_LOOKS`] looks. A `per_sec` of 0 is never hot.
    pub fn hot(&mut self, id: u64, applied: u64, now: Instant, per_sec: u64) -> bool {
        if per_sec == 0 {
            self.seen.remove(&id);
            return false;
        }
        let streak = self.seen.get(&id).map_or(0, |last| {
            let millis = now.saturating_duration_since(last.at).as_millis();
            let applied_since = u128::from(applied.saturating_sub(last.applied));
            let fast = millis > 0
                && applied_since.saturating_mul(1000) >= u128::from(per_sec).saturating_mul(millis);
            if fast {
                last.streak.saturating_add(1)
            } else {
                0
            }
        });
        // ALLOC: one entry a range this node leads, at most its groups.
        self.seen.insert(
            id,
            Seen {
                applied,
                at: now,
                streak,
            },
        );
        streak >= HOT_LOOKS
    }

    /// Starts range `id` over: after a split it begins, its rate is its own
    /// half's.
    pub fn forget(&mut self, id: u64) {
        self.seen.remove(&id);
    }

    /// Forgets the ranges not in `ids`.
    pub fn retain(&mut self, ids: &[u64]) {
        self.seen.retain(|id, _| ids.contains(id));
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn a_range_is_hot_after_three_fast_looks_in_a_row_only() {
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        let mut r = Rates::default();
        // 100 a second over 10 s looks, against a rate of 50.
        assert!(!r.hot(7, 0, at(0), 50), "a first look has no rate");
        assert!(!r.hot(7, 1_000, at(10), 50));
        assert!(!r.hot(7, 2_000, at(20), 50));
        assert!(r.hot(7, 3_000, at(30), 50));
        // One slow look starts the count again.
        assert!(!r.hot(7, 3_100, at(40), 50));
        assert!(!r.hot(7, 4_100, at(50), 50));
        // Exactly the rate counts.
        let mut r = Rates::default();
        for i in 0..4 {
            let hot = r.hot(1, 500 * i, at(10 * i), 50);
            assert_eq!(hot, i == 3, "look {i}");
        }
    }

    #[test]
    fn off_or_forgotten_is_never_hot_until_counted_again() {
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        let mut r = Rates::default();
        for i in 0..5 {
            assert!(!r.hot(1, 10_000 * i, at(i), 0));
        }
        for i in 0..4 {
            r.hot(1, 10_000 * i, at(i), 50);
        }
        r.forget(1);
        assert!(!r.hot(1, 50_000, at(5), 50));
        r.retain(&[]);
        assert!(r.seen.is_empty());
    }
}
