//! A request for the replica's snapshot, for a backup ([ADR 0910]): the
//! driver takes it between batches, so the snapshot is written by the one
//! thread that owns the host.
//!
//! [ADR 0910]: ../../../../../docs/adr/0910-the-state-role-backs-up-its-groups-to-an-object-store.md

use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use oss_state::host::{Export, Host};

use super::{Service, Shared};

/// One waiting request.
pub(super) struct Ask {
    answer: Mutex<Option<Result<Export, String>>>,
    ready: Condvar,
}

impl Ask {
    pub(super) fn put(&self, answer: Result<Export, String>) {
        *self.answer.lock().unwrap_or_else(PoisonError::into_inner) = Some(answer);
        self.ready.notify_all();
    }
}

// Answers every waiting request from `host`. A disk error finishes the host
// as for any input, so the driver stops after it (the caller checks).
// A snapshot being written is waited for first: an export writes one too.
pub(super) fn answer(shared: &Shared, host: &mut Host, asks: Vec<Arc<Ask>>) -> bool {
    let mut failed = !super::snapshots::settle(shared, host);
    for ask in asks {
        if failed {
            ask.put(Err("the replica failed".to_owned()));
            continue;
        }
        match host.export() {
            Ok(e) => ask.put(Ok(e)),
            Err(e) => {
                failed = true;
                ask.put(Err(format!("{e:?}")));
            }
        }
    }
    failed
}

// Turns away requests that will never be answered.
pub(super) fn refuse(asks: Vec<Arc<Ask>>) {
    for ask in asks {
        ask.put(Err("the replica stopped".to_owned()));
    }
}

impl Service {
    /// The replica's newest snapshot, taken now if anything applied since
    /// the last one, waiting up to `wait`. A snapshot scan holds the
    /// group's applies while it runs.
    ///
    /// # Errors
    /// The replica stopped or failed, or `wait` ran out.
    pub fn export(&self, wait: Duration) -> Result<Export, String> {
        let ask = Arc::new(Ask {
            answer: Mutex::new(None),
            ready: Condvar::new(),
        });
        {
            let mut q = lock(&self.shared);
            if q.closed || self.failed() || self.removed() {
                return Err("the replica stopped".to_owned());
            }
            if self.stuck() {
                return Err("the replica is stuck".to_owned());
            }
            q.exports.push(Arc::clone(&ask));
        }
        self.shared.wake.notify_one();
        let deadline = Instant::now()
            .checked_add(wait)
            .unwrap_or_else(Instant::now);
        let mut held = ask.answer.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(answer) = held.take() {
                return answer;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err("the snapshot was not ready in time".to_owned());
            }
            // A driver that panicked drops its requests unanswered: look at
            // its state every second rather than wait out the deadline.
            if self.failed() {
                return Err("the replica failed".to_owned());
            }
            held = ask
                .ready
                .wait_timeout(held, left.min(Duration::from_secs(1)))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

fn lock(shared: &Shared) -> std::sync::MutexGuard<'_, super::Queues> {
    shared.queues.lock().unwrap_or_else(PoisonError::into_inner)
}
