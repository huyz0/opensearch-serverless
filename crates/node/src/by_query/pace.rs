//! A single account for all slices. A task waits before fetching a page,
//! after dropping the preceding batch and its write admission.
use oss_rest::RestError;
use std::sync::{
    Condvar, Mutex, PoisonError,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

pub(super) fn rate(value: &str) -> Result<u32, RestError> {
    if value == "-1" {
        return Ok(0);
    }
    value
        .parse::<u32>()
        .ok()
        .filter(|v| (1..=1_000_000).contains(v))
        .ok_or_else(|| {
            RestError::illegal_argument(
                "requests_per_second must be -1 or an integer from 1 to 1000000",
            )
        })
}

#[derive(Clone, Debug, Default)]
struct Account {
    rate: Option<u32>,
    // Millionths of one document. Only in-flight pages can add to debt.
    debt: u128,
    last: Option<Instant>,
    waited: Duration,
    waiting: usize,
}

impl Account {
    fn settle(&mut self, now: Instant) {
        let rate = u128::from(self.rate.unwrap_or_default());
        if let Some(last) = self.last.replace(now) {
            let paid = now
                .saturating_duration_since(last)
                .as_micros()
                .saturating_mul(rate);
            self.debt = self.debt.saturating_sub(paid);
        }
    }
    fn delay(&self) -> Duration {
        let Some(rate) = self.rate.filter(|n| *n > 0) else {
            return Duration::ZERO;
        };
        let micros = self.debt.div_ceil(u128::from(rate));
        Duration::from_micros(u64::try_from(micros).unwrap_or(u64::MAX))
    }
}

#[derive(Debug, Default)]
pub(super) struct Pace {
    pub(super) stopped: AtomicBool,
    state: Mutex<Account>,
    wake: Condvar,
}

/// A failed slice must wake its peers before the parent joins them in order.
pub(super) struct StopOnPanic<'a>(pub(super) &'a Pace);

impl Drop for StopOnPanic<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.cancel();
        }
    }
}

impl Pace {
    pub(super) fn set(&self, rate: u32, initial: bool) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if initial && state.rate.is_some() {
            return;
        }
        state.settle(Instant::now());
        state.rate = Some(rate);
        if rate == 0 {
            state.debt = 0;
        }
        self.wake.notify_all();
    }

    pub(super) fn cancel(&self) {
        // Synchronize with the flag check inside wait before waking every slice.
        let _guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        self.stopped.store(true, Ordering::Relaxed);
        self.wake.notify_all();
    }

    pub(super) fn wait(&self, cancel: &AtomicBool) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        while state.debt != 0
            && !cancel.load(Ordering::Relaxed)
            && !self.stopped.load(Ordering::Relaxed)
        {
            let start = Instant::now();
            state.settle(start);
            let delay = state.delay();
            if delay.is_zero() {
                break;
            }
            state.waiting = state.waiting.saturating_add(1);
            let (mut next, _) = self
                .wake
                .wait_timeout(state, delay)
                .unwrap_or_else(PoisonError::into_inner);
            next.waiting = next.waiting.saturating_sub(1);
            next.waited = next.waited.saturating_add(start.elapsed());
            state = next;
        }
    }

    pub(super) fn charge(&self, docs: usize) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.rate.unwrap_or_default() == 0 {
            return;
        }
        state.settle(Instant::now());
        state.debt = state
            .debt
            .saturating_add((docs as u128).saturating_mul(1_000_000));
    }

    pub(super) fn fields(&self) -> String {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        state.settle(Instant::now());
        let rate = state.rate.filter(|r| *r != 0).map_or(-1, i64::from);
        let left = if state.waiting > 0 {
            state.delay().as_millis()
        } else {
            0
        };
        // ALLOC: three bounded numeric status fields.
        format!(
            r#""throttled_millis":{},"requests_per_second":{rate}.0,"throttled_until_millis":{left}"#,
            state.waited.as_millis()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rethrottle_stopped_walk_skips_storage() {
        use super::super::{BulkBudget, Hit, QuerySource, ShardMatches, Source};
        struct NoReads;
        impl ShardMatches for NoReads {
            fn newest(&self, _: &str, _: u32, _: &str) -> Result<Option<i64>, RestError> {
                panic!("unexpected shard lookup")
            }

            fn page(
                &self,
                _: &str,
                _: u32,
                _: &str,
                _: i64,
                _: Option<i64>,
                _: usize,
            ) -> Result<Vec<Hit>, RestError> {
                panic!("unexpected page fetch")
            }
        }
        for cancelled in [Some(true), Some(false), None] {
            let pace = Pace::default();
            if cancelled == Some(false) {
                pace.cancel();
            }
            let source = QuerySource {
                matches: &NoReads,
                budget: &BulkBudget::new(1024, 1),
                index: "logs",
                query: "{}",
                cancel: &AtomicBool::new(cancelled.unwrap_or(false)),
                pace: &pace,
            };
            if cancelled.is_none() {
                pace.set(1, true);
                pace.charge(10);
                std::thread::scope(|scope| {
                    scope.spawn(|| assert!(source.page(0, 1, None, 1).unwrap().is_empty()));
                    let start = Instant::now();
                    while pace.state.lock().unwrap().waiting == 0
                        && start.elapsed() < Duration::from_secs(3)
                    {
                        std::thread::yield_now();
                    }
                    pace.cancel();
                });
                assert!(!pace.state.lock().unwrap().waited.is_zero());
            }
            assert_eq!(source.newest(0).unwrap(), None);
            assert!(source.page(0, 1, None, 1).unwrap().is_empty());
        }
    }

    #[test]
    fn rethrottle_shared_debt_tracks_rates_and_wakes() {
        let pace = Pace::default();
        pace.charge(500);
        assert_eq!(pace.state.lock().unwrap().debt, 0);
        pace.set(10, true);
        let start = Instant::now();
        let mut state = Account {
            last: Some(start),
            rate: Some(10),
            debt: 30_000_000,
            ..Account::default()
        };
        state.settle(start.checked_add(Duration::from_secs(1)).unwrap());
        assert_eq!(state.delay(), Duration::from_secs(2));
        pace.charge(500);
        pace.set(20, false);
        assert!(pace.state.lock().unwrap().debt > 0);
        assert!(pace.fields().ends_with(r#""throttled_until_millis":0"#));
        pace.set(40, true);
        assert_eq!(pace.state.lock().unwrap().rate, Some(20));
        pace.set(0, false);
        assert_eq!(pace.state.lock().unwrap().debt, 0);
    }

    #[test]
    fn rethrottle_interrupts_waiting_tasks() {
        for reason in ["cancel", "failure", "panic", "speedup"] {
            let pace = Pace::default();
            pace.set(1, true);
            pace.charge(30);
            let stop = AtomicBool::new(false);
            let start = Instant::now();
            std::thread::scope(|scope| {
                scope.spawn(|| pace.wait(&stop));
                while pace.state.lock().unwrap().waiting == 0
                    && start.elapsed() < Duration::from_secs(3)
                {
                    std::thread::yield_now();
                }
                if reason == "panic" {
                    assert!(
                        scope
                            .spawn(|| {
                                let _guard = StopOnPanic(&pace);
                                panic!("slice failed");
                            })
                            .join()
                            .is_err()
                    );
                } else if reason != "speedup" {
                    stop.store(reason == "cancel", Ordering::Relaxed);
                    pace.cancel();
                } else {
                    pace.set(0, false);
                }
            });
            assert!(start.elapsed() < Duration::from_secs(5));
            assert!(!pace.state.lock().unwrap().waited.is_zero());
        }
    }
}
