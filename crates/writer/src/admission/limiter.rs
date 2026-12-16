//! The write limiter: additive increase, multiplicative decrease on the
//! writes in flight, driven by how the object store answers log appends.
//!
//! Port of the shell's `WriteBackpressure`. A write is admitted or refused
//! before anything is applied, so a refused write is in neither the engine
//! nor the log, and an admitted one is acknowledged only once its record
//! has landed.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

const MILLI: u64 = 1_000_000;
/// At most one cut in this long, in nanoseconds.
const CUT_EVERY: u64 = 500 * MILLI;
const SECOND: u64 = 1_000 * MILLI;
const MAX_RETRY_AFTER: u64 = 30;

/// Why a write was refused, with the hint a client acts on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Throttled {
    /// How long to wait before trying again, in seconds: 1 to 30.
    pub retry_after_secs: u64,
    /// The refusal in words, for the 429's body.
    pub reason: String,
}

impl fmt::Display for Throttled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.reason)
    }
}

impl std::error::Error for Throttled {}

/// The wait a pressure of `pressure` nanoseconds asks of a client, in whole
/// seconds plus one, between 1 and 30.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn retry_after_of(pressure: f64) -> u64 {
    ((pressure as u64) / SECOND)
        .saturating_add(1)
        .clamp(1, MAX_RETRY_AFTER)
}

/// What the limiter is doing now.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stats {
    /// The most writes it lets wait now.
    pub limit: usize,
    /// Writes admitted and not yet released.
    pub in_flight: usize,
    /// The smoothed append time, in milliseconds.
    pub append_millis: u64,
    /// Writes refused so far.
    pub refused: u64,
}

/// One admitted write.
#[derive(Clone, Copy, Debug)]
struct Waiting {
    /// When its wait began: its admission, or its staging in the log.
    since: u64,
    /// Whether it is queued behind its shard's pipeline, not yet in the log.
    queued: bool,
}

#[derive(Debug)]
struct State {
    limit: f64,
    latency: f64,
    last_cut: Option<u64>,
    /// Admitted writes by admission order, the first the oldest.
    waiting: BTreeMap<u64, Waiting>,
    admissions: u64,
    refused: u64,
}

#[derive(Debug)]
struct Inner {
    target: u64,
    budget: u64,
    min: usize,
    max: usize,
    state: Mutex<State>,
}

impl State {
    /// How long the oldest write in the log and the oldest queued behind a
    /// pipeline have waited at `now`, in nanoseconds. A scan of at most the
    /// limit (1,024 by default) entries under the lock.
    fn oldest_waits(&self, now: u64) -> (u64, u64) {
        let (mut logged, mut queued) = (now, now);
        for w in self.waiting.values() {
            let oldest = if w.queued { &mut queued } else { &mut logged };
            *oldest = (*oldest).min(w.since);
        }
        (now.saturating_sub(logged), now.saturating_sub(queued))
    }
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, State> {
        // Every update is a few steps that cannot panic, so a poisoned lock
        // still holds consistent counts.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Cuts the limit by a third, at most once in [`CUT_EVERY`].
    fn slow(&self, s: &mut State, now: u64) {
        if s.last_cut
            .is_none_or(|at| now.saturating_sub(at) > CUT_EVERY)
        {
            #[allow(clippy::cast_precision_loss)]
            let floor = self.min as f64;
            s.limit = floor.max(s.limit * (2.0 / 3.0));
            s.last_cut = Some(now);
        }
    }
}

/// What a limiter is built from: the values of the
/// `serverless.write.backpressure.*` settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LimiterConfig {
    /// An append slower than this, in milliseconds, is a sign to back off.
    pub target_millis: u64,
    /// While appends take longer than this, writes beyond the minimum wait.
    pub budget_millis: u64,
    /// The fewest writes let through at once.
    pub min_in_flight: usize,
    /// The most.
    pub max_in_flight: usize,
}

impl Default for LimiterConfig {
    fn default() -> Self {
        Self {
            target_millis: 1_000,
            budget_millis: 5_000,
            min_in_flight: 4,
            max_in_flight: 1_024,
        }
    }
}

impl LimiterConfig {
    /// A limiter of these values.
    pub fn build(&self) -> WriteLimiter {
        WriteLimiter::new(
            self.target_millis,
            self.budget_millis,
            self.min_in_flight,
            self.max_in_flight,
        )
    }
}

/// A slot for one admitted write, given back on drop.
#[derive(Debug)]
pub struct Permit {
    inner: Arc<Inner>,
    key: u64,
}

impl Permit {
    /// Marks the write as queued behind its shard's pipeline: its wait is
    /// the queue's, not the store's, until [`Permit::staged`]. A queue
    /// that outlasts the budget still refuses new writes, but never cuts
    /// the limit, since the store is not what is slow.
    pub fn queued(&self) {
        if let Some(w) = self.inner.lock().waiting.get_mut(&self.key) {
            w.queued = true;
        }
    }

    /// Marks the write as staged in the log at `now`: from here its wait
    /// is the store's.
    pub fn staged(&self, now: u64) {
        if let Some(w) = self.inner.lock().waiting.get_mut(&self.key) {
            *w = Waiting {
                since: now,
                queued: false,
            };
        }
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        self.inner.lock().waiting.remove(&self.key);
    }
}

/// How many writes a node lets wait on the store at once.
#[derive(Clone, Debug)]
pub struct WriteLimiter {
    inner: Arc<Inner>,
}

impl WriteLimiter {
    /// A limiter: an append slower than `target_millis` is a sign to back
    /// off; while appends take longer than `budget_millis` (raised to at
    /// least the target), writes beyond `min` in flight are refused; the
    /// limit stays between `min` (at least 1) and `max`, and starts at `max`.
    pub fn new(target_millis: u64, budget_millis: u64, min: usize, max: usize) -> Self {
        let target = target_millis.max(1).saturating_mul(MILLI);
        let budget = budget_millis.max(target_millis).saturating_mul(MILLI);
        let min = min.max(1);
        let max = max.max(min);
        #[allow(clippy::cast_precision_loss)]
        let limit = max as f64;
        Self {
            inner: Arc::new(Inner {
                target,
                budget,
                min,
                max,
                state: Mutex::new(State {
                    limit,
                    latency: 0.0,
                    last_cut: None,
                    // ALLOC: one entry a write in flight, at most the limit.
                    waiting: BTreeMap::new(),
                    admissions: 0,
                    refused: 0,
                }),
            }),
        }
    }

    /// Admits one write at `now` (nanoseconds on any steady clock), or
    /// refuses it.
    ///
    /// # Errors
    ///
    /// [`Throttled`] when the store is too slow to take it now.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    pub fn admit(&self, now: u64) -> Result<Permit, Throttled> {
        let inner = &self.inner;
        let mut s = inner.lock();
        // The oldest write still waiting, as well as how long appends took:
        // an append is only measured once it ends, and a store answering
        // SlowDown keeps appends in retries for tens of seconds.
        let (oldest_wait, queued_wait) = s.oldest_waits(now);
        if oldest_wait > inner.target {
            inner.slow(&mut s, now);
        }
        let limit = s.limit.floor() as usize;
        let pressure = s.latency.max(oldest_wait as f64);
        let current = s.waiting.len().saturating_add(1);
        if queued_wait as f64 > inner.budget as f64 && current > inner.min {
            s.refused = s.refused.saturating_add(1);
            let retry_after_secs = retry_after_of(pressure.max(queued_wait as f64));
            return Err(Throttled {
                // ALLOC: error path; one message.
                reason: format!(
                    "writes to a busy shard are queued behind its log window (the oldest has \
                     waited {} ms; {} writes already waiting, limit {limit}); retry after \
                     {retry_after_secs} s",
                    queued_wait / MILLI,
                    current.saturating_sub(1),
                ),
                retry_after_secs,
            });
        }
        if current > limit || (pressure > inner.budget as f64 && current > inner.min) {
            s.refused = s.refused.saturating_add(1);
            let retry_after_secs = retry_after_of(pressure);
            return Err(Throttled {
                retry_after_secs,
                // ALLOC: error path; one message.
                reason: format!(
                    "the object store is slow to take writes (an append is taking about {} ms; \
                     {} writes already waiting, limit {limit}); retry after {retry_after_secs} s",
                    (pressure as u64) / MILLI,
                    current.saturating_sub(1),
                ),
            });
        }
        s.admissions = s.admissions.saturating_add(1);
        let key = s.admissions;
        s.waiting.insert(
            key,
            Waiting {
                since: now,
                queued: false,
            },
        );
        drop(s);
        Ok(Permit {
            inner: Arc::clone(&self.inner),
            key,
        })
    }

    /// What a refusal at `now` would tell a client to wait, in seconds, 1 to
    /// 30: the pressure in whole seconds plus one.
    #[allow(clippy::cast_precision_loss)]
    pub fn retry_after(&self, now: u64) -> u64 {
        let s = self.inner.lock();
        let (oldest_wait, queued_wait) = s.oldest_waits(now);
        retry_after_of(s.latency.max(oldest_wait.max(queued_wait) as f64))
    }

    /// Records how one log append went: it took `elapsed` nanoseconds and
    /// did or did not land, ending at `now`.
    #[allow(clippy::cast_precision_loss)]
    pub fn on_append(&self, now: u64, elapsed: u64, succeeded: bool) {
        let inner = &self.inner;
        let mut s = inner.lock();
        let sample = elapsed as f64;
        s.latency = if s.latency == 0.0 {
            sample
        } else {
            0.8 * s.latency + 0.2 * sample
        };
        let target = inner.target as f64;
        let max = inner.max as f64;
        // On the smoothed time, not each sample: a store answering in 300
        // to 600 ms with the odd append past the target must not be cut by
        // a third twice a second.
        if !succeeded || s.latency > target {
            inner.slow(&mut s, now);
        } else if s.latency < target / 2.0 {
            // Comfortably inside the target: grow geometrically; additive
            // growth alone takes an hour to climb back after a burst.
            s.limit = max.min(s.limit * 1.02 + 0.5);
        } else {
            s.limit = max.min(s.limit + 1.0 / s.limit.max(1.0) * 4.0);
        }
    }

    /// The current limit, writes in flight, smoothed append time and
    /// refusals so far.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    pub fn stats(&self) -> Stats {
        let s = self.inner.lock();
        Stats {
            limit: s.limit.floor() as usize,
            in_flight: s.waiting.len(),
            append_millis: (s.latency as u64) / MILLI,
            refused: s.refused,
        }
    }
}

#[cfg(test)]
mod edges;

#[cfg(test)]
mod tests;
