//! The forwarded health requests that wait (`executeHealth`'s observer):
//! a bounded list checked again on one thread whenever the leader applies
//! a state or empties its queue, each answered once it holds or its time
//! runs out, so no transport worker is held while one waits.

use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError, Weak};
use std::time::{Duration, Instant};

use oss_transport::exception::RemoteException;
use oss_transport::server::Later;
use oss_transport::stream::Output;

use super::super::committed::Committed;
use super::super::rest::deadline;
use super::super::rest::health::Ask;
use super::serve_health::write;
use super::{Answering, Unserved};

/// The most health requests waiting at once; past it one is refused as
/// `OpenSearchRejectedExecutionException`.
pub(crate) const MAX_WAITS: usize = 256;
/// The longest the thread sleeps without a change, to notice a stop.
const IDLE: Duration = Duration::from_secs(1);
/// The largest health answer written: one index at the shards level
/// takes a few dozen bytes and each of its shards a dozen.
const ANSWER_LIMIT: usize = 16 << 20;

/// A signal that the leader changed: a state applied, its queue emptied,
/// a wait added.
#[derive(Debug, Default)]
pub(crate) struct Wake {
    count: Mutex<u64>,
    changed: Condvar,
}

impl Wake {
    /// Notes a change.
    pub(crate) fn poke(&self) {
        let mut count = self.count.lock().unwrap_or_else(PoisonError::into_inner);
        *count = count.wrapping_add(1);
        self.changed.notify_all();
    }

    /// The change count once it differs from `seen`, or at `until`.
    fn wait(&self, seen: u64, until: Instant) -> u64 {
        let mut count = self.count.lock().unwrap_or_else(PoisonError::into_inner);
        while *count == seen {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            count = self
                .changed
                .wait_timeout(count, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        *count
    }
}

/// One waiting request.
pub(crate) struct Wait {
    ask: Ask,
    star_is_all: bool,
    events: bool,
    later: Later,
    deadline: Instant,
}

impl Wait {
    /// `ask`, answered through `later` by its timeout at the latest.
    pub(crate) fn new(ask: Ask, star_is_all: bool, events: bool, later: Later) -> Self {
        let deadline = deadline(ask.timeout());
        Self {
            ask,
            star_is_all,
            events,
            later,
            deadline,
        }
    }
}

/// The waiting requests and the thread that answers them.
pub(crate) struct Waits {
    held: Mutex<Vec<Wait>>,
    max: usize,
    mode: Arc<Answering>,
    committed: Arc<Committed>,
    /// Whether the thread started, once the first wait came.
    thread: OnceLock<bool>,
}

impl Waits {
    /// No request waiting yet; the thread starts with the first.
    pub(crate) fn new(mode: Arc<Answering>, committed: Arc<Committed>) -> Arc<Self> {
        Self::holding(MAX_WAITS, mode, committed)
    }

    /// As [`Waits::new`], holding at most `max` at once.
    pub(crate) fn holding(
        max: usize,
        mode: Arc<Answering>,
        committed: Arc<Committed>,
    ) -> Arc<Self> {
        Arc::new(Self {
            // ALLOC: at most `max` waits, grown as they come.
            held: Mutex::new(Vec::new()),
            max,
            mode,
            committed,
            thread: OnceLock::new(),
        })
    }

    /// Holds `wait` until it is met or runs out; refuses it past the
    /// bound, once the node stops, or with no thread to answer it.
    pub(crate) fn add(self: &Arc<Self>, wait: Wait) {
        let started = *self.thread.get_or_init(|| {
            let waits = Arc::downgrade(self);
            let started = std::thread::Builder::new()
                .name("stock-health-waits".to_owned())
                .spawn(move || run(&waits));
            if let Err(error) = &started {
                oss_obs::error!(
                    "stock cluster-manager could not start its health waits",
                    error = &error.to_string()
                );
            }
            started.is_ok()
        });
        if !started || self.committed.wait_change(u64::MAX, Instant::now()).closed {
            wait.later.fail(super::serve_health::not_leading());
            return;
        }
        {
            let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
            if held.len() < self.max {
                held.push(wait);
                drop(held);
                self.mode.wake.poke();
                return;
            }
        }
        wait.later.fail(RemoteException::rejected(
            "the Rust cluster manager holds as many health waits as it may",
        ));
    }

    /// Answers every wait met or out of time, or every one with the
    /// refusal Java retries once `closing`; returns the next deadline.
    ///
    /// The waits are taken out of the list to check them, so a request
    /// added meanwhile never waits on the check; each answer is written
    /// and sent before the next is, so one answer's bytes are held at a
    /// time. A peer that does not read holds this thread up to the
    /// server's write timeout.
    pub(crate) fn check(&self, closing: bool) -> Option<Instant> {
        let now = Instant::now();
        let state = match self.mode.get() {
            Unserved::Leading if !closing => self.committed.get(),
            Unserved::Leading | Unserved::HandingOn | Unserved::NotFound => None,
        };
        let settled = self.mode.load.pending() == 0;
        let taken = std::mem::take(&mut *self.held.lock().unwrap_or_else(PoisonError::into_inner));
        // ALLOC: at most `max` waits, moved back once checked.
        let mut kept = Vec::with_capacity(taken.len());
        let mut next: Option<Instant> = None;
        for wait in taken {
            let Some(state) = &state else {
                wait.later.fail(super::serve_health::not_leading());
                continue;
            };
            match wait.ask.check(state, wait.star_is_all) {
                Err(message) => wait.later.fail(super::serve_health::illegal(message)),
                Ok(checked) => {
                    let done = checked.done && (!wait.events || settled);
                    if done || now >= wait.deadline {
                        match encode(state, &checked, !done, &self.mode) {
                            Ok(bytes) => wait.later.answer(&bytes),
                            Err(failure) => wait.later.fail(failure),
                        }
                    } else {
                        next = Some(next.map_or(wait.deadline, |n| n.min(wait.deadline)));
                        kept.push(wait);
                    }
                }
            }
        }
        if !kept.is_empty() {
            self.held
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .append(&mut kept);
        }
        next
    }
}

/// Checks the waits whenever the leader changes, until the node stops or
/// the waits are dropped.
fn run(waits: &Weak<Waits>) {
    let mut seen = 0;
    loop {
        let Some(this) = waits.upgrade() else {
            return;
        };
        let closed = this.committed.wait_change(u64::MAX, Instant::now()).closed;
        let next = this.check(closed);
        if closed {
            return;
        }
        let idle = deadline(IDLE);
        let until = next.map_or(idle, |at| at.min(idle));
        let mode = Arc::clone(&this.mode);
        drop(this);
        seen = mode.wake.wait(seen, until);
    }
}

fn encode(
    state: &oss_stock_cluster_state::ClusterState,
    checked: &super::super::rest::health::Checked,
    timed_out: bool,
    mode: &Answering,
) -> Result<Vec<u8>, RemoteException> {
    // ALLOC: one answer at a time, at most ANSWER_LIMIT bytes.
    let mut bytes = Vec::new();
    write(
        state,
        checked,
        timed_out,
        mode,
        &mut Output::new(&mut bytes, ANSWER_LIMIT),
    )?;
    Ok(bytes)
}

#[cfg(test)]
#[path = "health_waits_tests.rs"]
mod tests;
