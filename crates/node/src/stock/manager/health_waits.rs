//! The forwarded health requests that wait (`executeHealth`'s observer):
//! a bounded list checked again on one thread whenever the leader applies
//! a state or empties its queue, each answered once it holds or its time
//! runs out, so no transport worker is held while one waits.

use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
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
/// The largest health answer written.
const ANSWER_LIMIT: usize = 64 << 20;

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
    mode: Arc<Answering>,
    committed: Arc<Committed>,
    thread: OnceLock<()>,
}

impl Waits {
    /// No request waiting yet; the thread starts with the first.
    pub(crate) fn new(mode: Arc<Answering>, committed: Arc<Committed>) -> Arc<Self> {
        Arc::new(Self {
            // ALLOC: at most MAX_WAITS waits, grown as they come.
            held: Mutex::new(Vec::new()),
            mode,
            committed,
            thread: OnceLock::new(),
        })
    }

    /// Holds `wait` until it is met or runs out; refuses it past
    /// [`MAX_WAITS`].
    pub(crate) fn add(self: &Arc<Self>, wait: Wait) {
        {
            let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
            if held.len() >= MAX_WAITS {
                drop(held);
                wait.later.fail(RemoteException::rejected(
                    "the Rust cluster manager holds as many health waits as it may",
                ));
                return;
            }
            held.push(wait);
        }
        self.thread.get_or_init(|| {
            let waits = Arc::clone(self);
            let started = std::thread::Builder::new()
                .name("stock-health-waits".to_owned())
                .spawn(move || waits.run());
            if let Err(error) = started {
                oss_obs::error!(
                    "stock cluster-manager could not start its health waits",
                    error = &error.to_string()
                );
                let held =
                    std::mem::take(&mut *self.held.lock().unwrap_or_else(PoisonError::into_inner));
                for wait in held {
                    wait.later.fail(RemoteException::rejected(
                        "the Rust cluster manager could not start its health waits",
                    ));
                }
            }
        });
        self.mode.wake.poke();
    }

    fn run(&self) {
        let mut seen = 0;
        loop {
            let closed = self.committed.wait_change(u64::MAX, Instant::now()).closed;
            let next = self.check(closed);
            if closed {
                return;
            }
            let idle = deadline(IDLE);
            let until = next.map_or(idle, |at| at.min(idle));
            seen = self.mode.wake.wait(seen, until);
        }
    }

    /// Answers every wait met or out of time (or all of them once
    /// `closing`); returns the next deadline.
    pub(crate) fn check(&self, closing: bool) -> Option<Instant> {
        let now = Instant::now();
        let state = match self.mode.get() {
            Unserved::Leading => self.committed.get(),
            Unserved::HandingOn | Unserved::NotFound => None,
        };
        let settled = self.mode.load.pending() == 0;
        // ALLOC: at most MAX_WAITS answers, sent once the list is let go.
        let mut answers = Vec::new();
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        let mut next: Option<Instant> = None;
        let mut index = 0;
        while index < held.len() {
            let wait = &held[index];
            let out_of_time = closing || now >= wait.deadline;
            let answer = match &state {
                None => Some(Err(super::serve_health::not_leading())),
                Some(state) => match wait.ask.check(state, wait.star_is_all) {
                    Err(message) => Some(Err(super::serve_health::illegal(message))),
                    Ok(checked) => {
                        let done = checked.done && (!wait.events || settled);
                        (done || out_of_time).then(|| encode(state, &checked, !done, &self.mode))
                    }
                },
            };
            match answer {
                Some(answer) => answers.push((held.swap_remove(index).later, answer)),
                None => {
                    next = Some(next.map_or(wait.deadline, |n| n.min(wait.deadline)));
                    index = index.saturating_add(1);
                }
            }
        }
        drop(held);
        for (later, answer) in answers {
            match answer {
                Ok(bytes) => later.answer(&bytes),
                Err(failure) => later.fail(failure),
            }
        }
        next
    }
}

fn encode(
    state: &oss_stock_cluster_state::ClusterState,
    checked: &super::super::rest::health::Checked,
    timed_out: bool,
    mode: &Answering,
) -> Result<Vec<u8>, RemoteException> {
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
