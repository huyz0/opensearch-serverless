//! When a candidate stands: the Java's `ElectionSchedulerFactory`.
//!
//! The first election falls a random time in `(0, initial]` after the
//! scheduler starts, plus a grace period; the `n`th one a random time in
//! `(0, min(initial + (n - 1) * back_off, max)]` after the one before,
//! plus the election's duration. Sans-IO: the host draws the random
//! numbers and keeps the clock.

use std::time::Duration;

/// The `cluster.election.*` node settings, at the Java's defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ElectionTimes {
    /// `cluster.election.initial_timeout`: 100 ms.
    pub initial: Duration,
    /// `cluster.election.back_off_time`: 100 ms.
    pub back_off: Duration,
    /// `cluster.election.max_timeout`: 10 s.
    pub max: Duration,
    /// `cluster.election.duration`: 500 ms.
    pub duration: Duration,
}

impl Default for ElectionTimes {
    fn default() -> Self {
        Self {
            initial: Duration::from_millis(100),
            back_off: Duration::from_millis(100),
            max: Duration::from_secs(10),
            duration: Duration::from_millis(500),
        }
    }
}

/// A setting out of its bounds, with the Java's wording.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimesError(pub String);

impl ElectionTimes {
    /// Checks each setting against the Java's bounds, and that the maximum
    /// is at least the initial timeout.
    ///
    /// # Errors
    ///
    /// The first setting out of bounds, named.
    pub fn validated(self) -> Result<Self, TimesError> {
        let ms = Duration::from_millis;
        let s = Duration::from_secs;
        for (key, value, low, high) in [
            (
                "cluster.election.initial_timeout",
                self.initial,
                ms(1),
                s(10),
            ),
            (
                "cluster.election.back_off_time",
                self.back_off,
                ms(1),
                s(60),
            ),
            ("cluster.election.max_timeout", self.max, ms(200), s(300)),
            ("cluster.election.duration", self.duration, ms(1), s(300)),
        ] {
            if value < low || value > high {
                return Err(TimesError(format!(
                    "failed to parse value [{}ms] for setting [{key}], must be in [{}ms, {}ms]",
                    value.as_millis(),
                    low.as_millis(),
                    high.as_millis()
                )));
            }
        }
        if self.max < self.initial {
            return Err(TimesError(format!(
                "[cluster.election.max_timeout] is [{}ms], but must be at least \
                 [cluster.election.initial_timeout] which is [{}ms]",
                self.max.as_millis(),
                self.initial.as_millis()
            )));
        }
        Ok(self)
    }
}

/// One scheduler: the attempts made since it started.
#[derive(Debug, Clone)]
pub struct ElectionScheduler {
    times: ElectionTimes,
    attempt: u64,
}

impl ElectionScheduler {
    /// A scheduler that has made no attempt.
    pub fn new(times: ElectionTimes) -> Self {
        Self { times, attempt: 0 }
    }

    /// The delay before the next attempt, drawn from `random`, after
    /// `grace`: the start's grace period for the first, else the election
    /// duration ([`ElectionScheduler::after_attempt`]).
    pub fn next_delay(&mut self, random: u64, grace: Duration) -> Duration {
        let millis = |d: Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
        let ceiling = millis(self.times.initial)
            .saturating_add(self.attempt.saturating_mul(millis(self.times.back_off)))
            .min(millis(self.times.max))
            .max(1);
        self.attempt = self.attempt.saturating_add(1);
        Duration::from_millis(positive_at_most(random, ceiling)).saturating_add(grace)
    }

    /// The grace before each attempt after the first.
    pub fn after_attempt(&self) -> Duration {
        self.times.duration
    }

    /// The attempts drawn so far.
    pub fn attempts(&self) -> u64 {
        self.attempt
    }
}

/// `toPositiveLongAtMost`: `random` folded into `[1, ceiling]`, as the
/// Java folds a signed random long (its absolute value, `MIN` as 0).
fn positive_at_most(random: u64, ceiling: u64) -> u64 {
    // A u64 drawn uniformly stands for the Java's signed long.
    let signed = i64::from_ne_bytes(random.to_ne_bytes());
    let non_negative = if signed == i64::MIN {
        0
    } else {
        signed.unsigned_abs()
    };
    non_negative
        .checked_rem(ceiling)
        .unwrap_or(0)
        .saturating_add(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delays_grow_by_the_back_off_up_to_the_maximum() {
        let mut scheduler = ElectionScheduler::new(ElectionTimes::default());
        // The largest draw lands on each ceiling.
        let top = u64::try_from(i64::MAX).unwrap_or(0);
        let ceilings: Vec<u128> = (0..120)
            .map(|_| scheduler.next_delay(top, Duration::ZERO).as_millis())
            .collect();
        assert_eq!(ceilings.first(), Some(&(u128::from(top % 100) + 1)));
        assert!(ceilings.iter().all(|d| *d >= 1 && *d <= 10_000));
        assert_eq!(scheduler.attempts(), 120);
    }

    #[test]
    fn every_delay_is_in_its_window_plus_the_grace() {
        let mut scheduler = ElectionScheduler::new(ElectionTimes::default());
        let grace = Duration::from_millis(500);
        for (attempt, random) in [0_u64, 99, 100, 101, u64::MAX, 1 << 63]
            .into_iter()
            .enumerate()
        {
            let ceiling = (100 + 100 * attempt as u128).min(10_000);
            let delay = scheduler.next_delay(random, grace).as_millis();
            assert!(delay > 500 && delay <= 500 + ceiling, "{attempt}: {delay}");
        }
    }

    #[test]
    fn the_java_fold_of_a_signed_long() {
        assert_eq!(positive_at_most(0, 100), 1);
        assert_eq!(positive_at_most(99, 100), 100);
        assert_eq!(positive_at_most(100, 100), 1);
        // -1 folds to 1, MIN to 0.
        assert_eq!(positive_at_most(u64::MAX, 100), 2);
        assert_eq!(positive_at_most(1 << 63, 100), 1);
    }

    #[test]
    fn settings_out_of_bounds_are_refused_by_name() {
        assert!(ElectionTimes::default().validated().is_ok());
        let low = ElectionTimes {
            max: Duration::from_millis(150),
            ..ElectionTimes::default()
        };
        let error = low.validated().expect_err("max below its floor");
        assert!(
            error.0.contains("cluster.election.max_timeout"),
            "{}",
            error.0
        );
        let inverted = ElectionTimes {
            initial: Duration::from_secs(5),
            max: Duration::from_secs(1),
            ..ElectionTimes::default()
        };
        let error = inverted.validated().expect_err("max below initial");
        assert!(error.0.contains("must be at least"), "{}", error.0);
        let zero = ElectionTimes {
            duration: Duration::ZERO,
            ..ElectionTimes::default()
        };
        assert!(zero.validated().is_err());
    }
}
