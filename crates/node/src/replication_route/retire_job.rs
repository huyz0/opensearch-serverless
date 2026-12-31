//! The source's automatic retire job (`docs/specs/serverless-clusters`
//! AC-40): one node of the source, the live member ranking first for
//! [`ROLE`], runs [`super::retire_pass`] when something may have made a
//! move's copies due, and at the time a hold ends.
//!
//! A pass runs when this node becomes the designated one, when its map's
//! epoch changes, when a move is recorded `flipped` here, at the earliest
//! hold end the last pass found, while a move's record lags a flip the map
//! shows (30 s, doubling to 10 min, 8 looks, then only a trigger), and
//! after a failed pass (5 s, doubling to 10 min; after 8 failures in a row
//! only a trigger or a hold's end brings the next).
//! Between them the job reads nothing: it wakes every few seconds only to
//! look at what this node already holds in memory, so an idle cluster's
//! job makes no request.

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use super::ReplicationService;

/// The role the job's node is chosen by.
pub(super) const ROLE: &str = "serverless-slot-retire";
/// How often the job looks at its triggers, reading nothing.
const LOOK_MILLIS: u64 = 5_000;
/// The first wait after a failed pass; doubled each failure after it.
const RETRY_MILLIS: u64 = 5_000;
/// The first wait while a record lags a flip; doubled each pass it lags.
const LAG_MILLIS: u64 = 30_000;
/// The longest wait after failed passes, or while a record lags.
const MAX_RETRY_MILLIS: u64 = 600_000;
/// Failed passes in a row after which only a trigger or a hold's end
/// brings the next.
const MAX_FAILURES: u32 = 8;
/// Passes in a row finding a record lagging after which only a trigger
/// looks again: a record a run left behind its flip waits for one.
const MAX_LAGS: u32 = 8;

/// What the job remembers between its looks.
#[derive(Default)]
struct Inner {
    /// A move was recorded `flipped` here since the last pass.
    woken: bool,
    /// The live members changed since the last look.
    looking: bool,
    /// Whether this node was the designated one at the last look.
    designated: bool,
    /// The map epoch at the last look.
    epoch: Option<u64>,
    /// When the earliest hold the last pass found ends.
    due_at: Option<u64>,
    /// When a failed pass is tried again, and the failures in a row.
    retry_at: Option<u64>,
    failures: u32,
    /// Passes in a row that found a record lagging a flip.
    lagged: u32,
}

impl Inner {
    /// Takes what a pass at `now` found.
    fn passed(&mut self, now: u64, passed: Result<super::retire_pass::Passed, String>) {
        let (next, lagging, failed) = match passed {
            Ok(p) => (p.next, p.lagging, p.failed),
            // The open moves did not read: what the last pass found stands.
            Err(why) => (self.due_at, false, Some(why)),
        };
        self.lagged = if lagging {
            self.lagged.saturating_add(1)
        } else {
            0
        };
        let lag_at = (lagging && self.lagged <= MAX_LAGS)
            .then(|| now.saturating_add(backoff(LAG_MILLIS, self.lagged)));
        self.due_at = [next, lag_at].into_iter().flatten().min();
        match failed {
            None => {
                self.retry_at = None;
                self.failures = 0;
            }
            Some(why) => {
                oss_obs::warn!("slot retire pass failed", reason = why.as_str());
                self.failures = self.failures.saturating_add(1);
                self.retry_at = (self.failures < MAX_FAILURES)
                    .then(|| now.saturating_add(backoff(RETRY_MILLIS, self.failures)));
            }
        }
    }

    /// Whether a pass is due at `now`, this node `designated` and its map
    /// at `epoch`; what it saw is kept for the next look.
    fn due(&mut self, now: u64, designated: bool, epoch: Option<u64>) -> bool {
        let became = designated && !self.designated;
        let moved = epoch != self.epoch;
        self.designated = designated;
        self.epoch = epoch;
        let woken = std::mem::take(&mut self.woken);
        if !designated || epoch.is_none() {
            return false;
        }
        if became {
            // A backoff from an earlier designation is not this one's.
            self.retry_at = None;
            self.failures = 0;
            return true;
        }
        let at = |t: Option<u64>| t.is_some_and(|t| t <= now);
        if self.failures > 0 {
            // Failed: the backoff or a hold's end brings the next pass, or
            // once it gave up, a trigger too.
            return match self.retry_at {
                Some(_) => at(self.retry_at) || at(self.due_at),
                None => moved || woken || at(self.due_at),
            };
        }
        moved || woken || at(self.due_at)
    }
}

/// `first` doubled for each of `times` past the first, at most
/// [`MAX_RETRY_MILLIS`].
fn backoff(first: u64, times: u32) -> u64 {
    first
        .saturating_mul(1u64 << times.saturating_sub(1).min(16))
        .min(MAX_RETRY_MILLIS)
}

/// The job's state and its wake.
#[derive(Default)]
pub(super) struct Job {
    inner: Mutex<Inner>,
    wake: Condvar,
}

impl Job {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Has the job look at its triggers now, without a pass of its own.
    fn look(&self) {
        self.lock().looking = true;
        self.wake.notify_all();
    }

    /// Tells the job a move was recorded `flipped`.
    pub(super) fn poke(&self) {
        self.lock().woken = true;
        self.wake.notify_all();
    }
}

/// Starts `service`'s job on a thread of its own, which ends once the
/// service is gone. A node with no view of the live members runs none.
pub(super) fn start(service: &Arc<ReplicationService>) {
    let Some(fleet) = &service.fleet else {
        return;
    };
    // Told only when the live processes change: the job looks at once
    // whether this node became the designated one.
    let watched = Arc::downgrade(&service.retire_job);
    fleet.watch(Box::new(move |_, _| {
        if let Some(job) = watched.upgrade() {
            job.look();
        }
    }));
    let weak = Arc::downgrade(service);
    let job = Arc::clone(&service.retire_job);
    let spawned = std::thread::Builder::new()
        .name("oss-slot-retire".to_owned())
        .spawn(move || work(&weak, &job));
    if let Err(e) = spawned {
        oss_obs::warn!(
            "slot retire job not started",
            reason = e.to_string().as_str()
        );
    }
}

/// Looks at the triggers until the service is gone.
fn work(service: &Weak<ReplicationService>, job: &Job) {
    loop {
        let Some(service) = service.upgrade() else {
            return;
        };
        let now = crate::clock::now_millis();
        if due(&service, job, now) {
            let passed = service.retire_pass();
            job.lock().passed(now, passed);
        }
        drop(service);
        let mut inner = job.lock();
        if inner.woken || std::mem::take(&mut inner.looking) {
            continue;
        }
        let until = [inner.due_at, inner.retry_at]
            .into_iter()
            .flatten()
            .min()
            .map_or(LOOK_MILLIS, |at| at.saturating_sub(now));
        let wait = Duration::from_millis(until.clamp(1, LOOK_MILLIS));
        let _ = job
            .wake
            .wait_timeout(inner, wait)
            .unwrap_or_else(PoisonError::into_inner);
    }
}

/// Whether a pass is due at `now`: by what this node holds in memory only.
fn due(service: &ReplicationService, job: &Job, now: u64) -> bool {
    let designated = service.role.lease_standing()
        && service
            .fleet
            .as_ref()
            .is_some_and(|fleet| fleet.designated(ROLE, &service.node));
    let epoch = service
        .live
        .routing()
        .and_then(Result::ok)
        .map(|m| m.map().epoch());
    job.lock().due(now, designated, epoch)
}

#[cfg(test)]
#[path = "retire_job_tests.rs"]
mod tests;
