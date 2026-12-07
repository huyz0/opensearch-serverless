//! [`Pace`]: how fast a copy may move bytes.

use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Charged after each chunk a copy receives; may sleep to hold a rate.
pub trait Pace: Send + Sync {
    /// Records `bytes` more moved, sleeping first if they arrived early.
    fn charge(&self, bytes: u64);
}

/// No limit.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoPace;

impl Pace for NoPace {
    fn charge(&self, _bytes: u64) {}
}

/// Time as a pace sees it, injected so tests need no real sleep.
pub trait PaceClock: Send + Sync {
    /// Time since an arbitrary fixed start.
    fn now(&self) -> Duration;
    /// Waits `d`.
    fn sleep(&self, d: Duration);
}

/// The process's monotonic clock.
#[derive(Debug)]
pub struct SystemClock {
    start: Instant,
}

impl Default for SystemClock {
    fn default() -> Self {
        Self {
            start: Instant::now(),
        }
    }
}

impl PaceClock for SystemClock {
    fn now(&self) -> Duration {
        self.start.elapsed()
    }

    fn sleep(&self, d: Duration) {
        std::thread::sleep(d);
    }
}

/// At most `bytes_per_second` on average, with at most one second of
/// credit: after `n` bytes since the pace's start, the caller waits until
/// `n / rate` seconds have passed since it. A pace left idle moves its
/// start forward so that it is never more than one second behind, so an
/// idle hour does not let an hour of bytes through unpaced.
pub struct RatePace<C: PaceClock> {
    bytes_per_second: u64,
    clock: C,
    // When the first charge came, and the bytes charged since.
    state: Mutex<Option<(Duration, u64)>>,
}

impl<C: PaceClock> RatePace<C> {
    /// A pace of `bytes_per_second` (at least 1) on `clock`.
    pub fn new(bytes_per_second: u64, clock: C) -> Self {
        Self {
            bytes_per_second: bytes_per_second.max(1),
            clock,
            state: Mutex::new(None),
        }
    }
}

/// The most idle credit a [`RatePace`] keeps.
const BURST: Duration = Duration::from_secs(1);

impl<C: PaceClock> RatePace<C> {
    /// When `sent` bytes since `start` are due.
    fn due(&self, start: Duration, sent: u64) -> Duration {
        let micros = u128::from(sent)
            .saturating_mul(1_000_000)
            .checked_div(u128::from(self.bytes_per_second))
            .unwrap_or(0);
        start.saturating_add(Duration::from_micros(
            u64::try_from(micros).unwrap_or(u64::MAX),
        ))
    }
}

impl<C: PaceClock> Pace for RatePace<C> {
    fn charge(&self, bytes: u64) {
        let now = self.clock.now();
        let due = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let (start, sent) = state.get_or_insert((now, 0));
            // Credit beyond one second is dropped: restart one second back.
            if self.due(*start, *sent).saturating_add(BURST) < now {
                *start = now.saturating_sub(BURST);
                *sent = 0;
            }
            *sent = sent.saturating_add(bytes);
            self.due(*start, *sent)
        };
        if let Some(wait) = due.checked_sub(now).filter(|w| !w.is_zero()) {
            self.clock.sleep(wait);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[derive(Default)]
    struct Fake {
        now: Mutex<Duration>,
        slept: Mutex<Duration>,
    }

    impl PaceClock for Arc<Fake> {
        fn now(&self) -> Duration {
            *self.now.lock().unwrap()
        }

        fn sleep(&self, d: Duration) {
            let mut now = self.now.lock().unwrap();
            *now = now.saturating_add(d);
            drop(now);
            let mut slept = self.slept.lock().unwrap();
            *slept = slept.saturating_add(d);
        }
    }

    #[test]
    fn a_rate_waits_until_the_bytes_are_due() {
        let clock = Arc::new(Fake::default());
        let pace = RatePace::new(1_000, Arc::clone(&clock));
        for _ in 0..10 {
            pace.charge(500);
        }
        assert_eq!(*clock.slept.lock().unwrap(), Duration::from_secs(5));
    }

    #[test]
    fn idle_time_buys_at_most_one_second_of_credit() {
        let clock = Arc::new(Fake::default());
        let pace = RatePace::new(1_000, Arc::clone(&clock));
        pace.charge(1_000);
        assert_eq!(*clock.slept.lock().unwrap(), Duration::from_secs(1));
        let idle = clock.now().saturating_add(Duration::from_secs(3_600));
        *clock.now.lock().unwrap() = idle;
        // One second of credit: the first 1,000 bytes pass at once...
        pace.charge(1_000);
        assert_eq!(*clock.slept.lock().unwrap(), Duration::from_secs(1));
        // ...and the next 5,000 wait five seconds, not nothing.
        for _ in 0..5 {
            pace.charge(1_000);
        }
        assert_eq!(*clock.slept.lock().unwrap(), Duration::from_secs(6));
    }

    #[test]
    fn no_pace_and_the_system_clock_do_not_block() {
        NoPace.charge(u64::MAX);
        let clock = SystemClock::default();
        clock.sleep(Duration::ZERO);
        assert!(clock.now() < Duration::from_secs(60));
        RatePace::new(0, SystemClock::default()).charge(0);
    }
}
