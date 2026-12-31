//! The source's automatic retire job (`docs/specs/serverless-clusters`
//! AC-40): one node of the source, the live member ranking first for
//! [`ROLE`], runs [`super::retire_pass`] when something may have made a
//! move's copies due, and at the time a hold ends.
//!
//! A pass runs when this node becomes the designated one, when its map's
//! epoch changes, when a move is recorded `flipped` here, at the earliest
//! hold end the last pass found, and after a failed pass with a backoff.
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
/// The longest wait after failed passes.
const MAX_RETRY_MILLIS: u64 = 600_000;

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
            let mut inner = job.lock();
            match passed {
                Ok(next) => {
                    inner.due_at = next;
                    inner.retry_at = None;
                    inner.failures = 0;
                }
                Err(why) => {
                    oss_obs::warn!("slot retire pass failed", reason = why.as_str());
                    let wait = RETRY_MILLIS
                        .saturating_mul(1u64 << inner.failures.min(16))
                        .min(MAX_RETRY_MILLIS);
                    inner.failures = inner.failures.saturating_add(1);
                    inner.retry_at = Some(now.saturating_add(wait));
                }
            }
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
    let mut inner = job.lock();
    let became = designated && !inner.designated;
    let moved = epoch != inner.epoch;
    inner.designated = designated;
    inner.epoch = epoch;
    let woken = std::mem::take(&mut inner.woken);
    let at = |t: Option<u64>| t.is_some_and(|t| t <= now);
    if !designated || epoch.is_none() {
        return false;
    }
    if inner.retry_at.is_some() {
        // Failed: only the backoff brings the next pass.
        return at(inner.retry_at);
    }
    became || moved || woken || at(inner.due_at)
}
