//! [`ClassPace`]: one rate shared by two classes of copy, writers' asks
//! first, with a floor for drains' and repairs' asks
//! (docs/specs/ebs-recopy-time).
//!
//! Every byte of either class counts against the total rate, so the two
//! together never pass it (beyond the one second of idle credit a
//! [`RatePace`](super::RatePace) also keeps). A class alone may take the
//! whole rate. While both copy, the bulk class is held to its floor, a
//! quarter of the rate (or its cap when lower), and the publish class to
//! the rest; a bulk cap, when set, bounds the bulk class at all times.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use super::pace::{Pace, PaceClock};

/// The bulk class's floor while both copy: the rate divided by this.
pub const BULK_FLOOR_PARTS: u64 = 4;

/// A class counts as copying until this long after its last charge, or
/// after that charge is due when later, so a copy between two chunks is
/// not taken for an idle one.
const ACTIVE: Duration = Duration::from_millis(250);

/// The rate kept free for the publish class to grow into while bulk
/// copies run: the rate divided by this.
const HEADROOM_PARTS: u64 = 8;

/// How long the publish class's recent rate is measured over.
const WINDOW: Duration = Duration::from_millis(500);

/// The most idle credit any schedule keeps.
const BURST: Duration = Duration::from_secs(1);

/// The longest a charge sleeps before it looks for a new rate.
const SLICE: Duration = Duration::from_millis(100);

/// Which class a copy is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// A writer's ask before it publishes: bytes first.
    Publish,
    /// A drain's or a repair's ask: the rest, with a floor.
    Bulk,
}

impl Class {
    const fn index(self) -> usize {
        match self {
            Self::Publish => 0,
            Self::Bulk => 1,
        }
    }

    const fn other(self) -> Self {
        match self {
            Self::Publish => Self::Bulk,
            Self::Bulk => Self::Publish,
        }
    }
}

/// Bytes charged since a start, priced at a rate.
#[derive(Clone, Copy, Debug)]
struct Schedule {
    start: Duration,
    sent: u64,
}

impl Schedule {
    /// Adds `bytes` at `now` and returns when they are due at `rate`; idle
    /// credit past [`BURST`] is dropped.
    fn add(slot: &mut Option<Self>, now: Duration, bytes: u64, rate: u64) -> Duration {
        let schedule = slot.get_or_insert(Self {
            start: now,
            sent: 0,
        });
        // A charge still sleeping on another schedule is forgotten here too:
        // at most one chunk a sleeping copier past the second of credit.
        if due(schedule.start, schedule.sent, rate).saturating_add(BURST) < now {
            schedule.start = now.saturating_sub(BURST);
            schedule.sent = 0;
        }
        schedule.sent = schedule.sent.saturating_add(bytes);
        due(schedule.start, schedule.sent, rate)
    }
}

/// When `sent` bytes since `start` are due at `rate`.
fn due(start: Duration, sent: u64, rate: u64) -> Duration {
    let micros = u128::from(sent)
        .saturating_mul(1_000_000)
        .checked_div(u128::from(rate.max(1)))
        .unwrap_or(0);
    start.saturating_add(Duration::from_micros(
        u64::try_from(micros).unwrap_or(u64::MAX),
    ))
}

#[derive(Debug, Default)]
struct State {
    total: Option<Schedule>,
    /// Each class's own schedule, kept only while the other copies.
    own: [Option<Schedule>; 2],
    cap: Option<Schedule>,
    /// The latest of each class's charges and the instants they are due.
    last: [Option<Duration>; 2],
    /// The publish class's recent bytes.
    publish: Recent,
}

/// Bytes charged in the current window and the rate of the one before.
#[derive(Debug, Default)]
struct Recent {
    start: Duration,
    bytes: u64,
    before: u64,
}

impl Recent {
    /// Starts a new window at `now` once the current one is over.
    fn roll(&mut self, now: Duration) {
        let elapsed = now.saturating_sub(self.start);
        if elapsed < WINDOW {
            return;
        }
        // A window followed by an idle one says nothing of now.
        self.before = if elapsed < WINDOW.saturating_mul(2) {
            per_second(self.bytes, elapsed)
        } else {
            0
        };
        self.start = now;
        self.bytes = 0;
    }

    fn add(&mut self, bytes: u64) {
        self.bytes = self.bytes.saturating_add(bytes);
    }

    /// The recent rate: the last window's, or the current one's over a
    /// whole window when higher.
    fn rate(&self, now: Duration) -> u64 {
        let elapsed = now.saturating_sub(self.start).max(WINDOW);
        self.before.max(per_second(self.bytes, elapsed))
    }
}

/// `bytes` over `elapsed`, a second's worth.
fn per_second(bytes: u64, elapsed: Duration) -> u64 {
    let rate = u128::from(bytes)
        .saturating_mul(1_000_000)
        .checked_div(elapsed.as_micros().max(1))
        .unwrap_or(0);
    u64::try_from(rate).unwrap_or(u64::MAX)
}

/// One rate shared by a publish class and a bulk class.
#[derive(Debug)]
pub struct TwoClassPace<C: PaceClock> {
    rate: AtomicU64,
    bulk_cap: AtomicU64,
    clock: C,
    state: Mutex<State>,
    changes: AtomicU64,
}

impl<C: PaceClock> TwoClassPace<C> {
    /// A pace of `bytes_per_second` in all (0 paces nothing), the bulk
    /// class also at most `bulk_cap` (0 is no cap), on `clock`.
    pub fn new(bytes_per_second: u64, bulk_cap: u64, clock: C) -> Self {
        Self {
            rate: AtomicU64::new(bytes_per_second),
            bulk_cap: AtomicU64::new(bulk_cap),
            clock,
            state: Mutex::default(),
            changes: AtomicU64::new(0),
        }
    }

    /// Puts the total rate and the bulk cap in force at once: what was
    /// charged is forgotten and a sleeping charge ends within 100 ms.
    pub fn set_rates(&self, bytes_per_second: u64, bulk_cap: u64) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let old_rate = self.rate.swap(bytes_per_second, Ordering::Relaxed);
        let old_cap = self.bulk_cap.swap(bulk_cap, Ordering::Relaxed);
        if old_rate != bytes_per_second || old_cap != bulk_cap {
            *state = State::default();
            self.changes.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// The total rate in force; 0 paces nothing.
    pub fn rate(&self) -> u64 {
        self.rate.load(Ordering::Relaxed)
    }

    /// The bulk cap in force; 0 is none.
    pub fn bulk_cap(&self) -> u64 {
        self.bulk_cap.load(Ordering::Relaxed)
    }

    /// Records `bytes` more of `class` and returns when they are due, with
    /// the count of rate changes so far; `None` when nothing is paced.
    fn reserve(&self, class: Class, bytes: u64) -> Option<(Duration, u64)> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let rate = self.rate();
        if rate == 0 {
            return None;
        }
        let now = self.clock.now();
        state.publish.roll(now);
        let mut due = Schedule::add(&mut state.total, now, bytes, rate);
        let other = class.other().index();
        let contended = state.last[other].is_some_and(|d| d.saturating_add(ACTIVE) >= now);
        let mine = class.index();
        let cap = self.bulk_cap();
        let publishing = state.publish.rate(now);
        if class == Class::Publish {
            state.publish.add(bytes);
        }
        if contended {
            // The bulk class's floor, or its cap when lower, is kept from the
            // publish class; the bulk class takes what publishing leaves,
            // less an eighth of the rate the publish class grows into.
            let floor = rate.checked_div(BULK_FLOOR_PARTS).unwrap_or(0).max(1);
            let floor = if cap > 0 { floor.min(cap) } else { floor };
            let headroom = rate.checked_div(HEADROOM_PARTS).unwrap_or(0);
            let share = match class {
                Class::Publish => rate.saturating_sub(floor).max(1),
                Class::Bulk => rate
                    .saturating_sub(publishing)
                    .saturating_sub(headroom)
                    .max(floor),
            };
            if let Some(own) = state.own.get_mut(mine) {
                due = due.max(Schedule::add(own, now, bytes, share));
            }
        } else if let Some(own) = state.own.get_mut(mine) {
            // Alone: a later contention starts its share from then.
            *own = None;
        }
        if class == Class::Bulk && cap > 0 {
            due = due.max(Schedule::add(&mut state.cap, now, bytes, cap));
        }
        // Copying from now until its charge is due, however early that is.
        let seen = due.max(now);
        if let Some(last) = state.last.get_mut(mine) {
            *last = Some(last.map_or(seen, |l| l.max(seen)));
        }
        Some((due, self.changes.load(Ordering::Relaxed)))
    }

    fn charge(&self, class: Class, bytes: u64) {
        let Some((due, changes)) = self.reserve(class, bytes) else {
            return;
        };
        while let Some(wait) = due.checked_sub(self.clock.now()).filter(|w| !w.is_zero()) {
            if self.changes.load(Ordering::Relaxed) != changes {
                return;
            }
            self.clock.sleep(wait.min(SLICE));
        }
    }
}

/// One class's view of a [`TwoClassPace`], the [`Pace`] its copier charges.
#[derive(Debug)]
pub struct ClassPace<C: PaceClock> {
    pace: Arc<TwoClassPace<C>>,
    class: Class,
}

impl<C: PaceClock> ClassPace<C> {
    /// `class`'s view of `pace`.
    pub fn new(pace: Arc<TwoClassPace<C>>, class: Class) -> Self {
        Self { pace, class }
    }
}

impl<C: PaceClock> Pace for ClassPace<C> {
    fn charge(&self, bytes: u64) {
        self.pace.charge(self.class, bytes);
    }
}

#[cfg(test)]
#[path = "classes_tests.rs"]
mod tests;
