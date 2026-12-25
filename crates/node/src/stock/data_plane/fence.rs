//! When a stock member's bucket node lease is renewed (ADR 0218's hosting
//! amendment): only while the member follows a manager and that manager's
//! applied state lists it. The lease is the write log's epoch register and
//! the fence a successor's takeover reads, not membership: a member the
//! manager dropped, or one that lost its manager, stops renewing and lets
//! go of every shard it writes at once, so its lease lapses within a
//! lifetime and a successor can take the heads.
//!
//! A renewal the lease's own checks refuse (revoked by a successor, or
//! lapsed before it landed) also lets go, as a serverless node's does.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use oss_stock_cluster_state::ClusterState;

use super::super::committed::{Committed, Seen};

/// Why the member let go of its shards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Release {
    /// The member follows no manager, or a state of another one.
    NoManager,
    /// The applied state does not list the member.
    NotListed,
    /// A renewal found the lease revoked or lapsed.
    Revoked,
    /// The member is stopping.
    Stopping,
}

impl Release {
    /// The reason, named for the log.
    pub(crate) fn why(self) -> &'static str {
        match self {
            Self::NoManager => "the member follows no manager",
            Self::NotListed => "the manager's applied state does not list the member",
            Self::Revoked => "the bucket node lease was revoked or lapsed",
            Self::Stopping => "the member is stopping",
        }
    }
}

/// What the fence drives: the lease and the shards it fences.
pub(crate) trait Fenced: Send + Sync {
    /// Renews the lease when its period is due at `now`: one request when
    /// it is, none otherwise. A failure is logged, and retried by the
    /// lease's own pace.
    fn renew_if_due(&self, now: Instant);

    /// Whether a renewal found the lease revoked or lapsed since the last
    /// call. Costs no request.
    fn take_revoked(&self) -> bool;

    /// Lets go of every shard the member writes. Costs no request.
    fn release(&self, why: Release);
}

/// Whether `seen` lets the member `local` renew: it follows a manager, the
/// state applied is that manager's, and the state lists the member.
pub(crate) fn holds(seen: &Seen, local: &str) -> Result<(), Release> {
    let (Some(state), Some(leader)) = (&seen.state, &seen.leader) else {
        return Err(Release::NoManager);
    };
    if state.nodes.cluster_manager.as_deref() != Some(leader.as_str()) {
        return Err(Release::NoManager);
    }
    if listed(state, local) {
        Ok(())
    } else {
        Err(Release::NotListed)
    }
}

fn listed(state: &ClusterState, local: &str) -> bool {
    state.nodes.nodes.contains_key(local)
}

/// The renewal thread; dropping it stops the thread and lets go of every
/// shard.
pub(crate) struct Fence {
    stopping: Arc<AtomicBool>,
    committed: Arc<Committed>,
    thread: Option<JoinHandle<()>>,
}

impl Fence {
    /// Starts the thread for the member `local`, waking on every change of
    /// `committed` and at least every `tick`.
    ///
    /// # Errors
    ///
    /// The thread not starting.
    pub(crate) fn start(
        local: String,
        committed: Arc<Committed>,
        fenced: Arc<dyn Fenced>,
        tick: Duration,
    ) -> std::io::Result<Self> {
        let stopping = Arc::new(AtomicBool::new(false));
        let (slot, stop) = (Arc::clone(&committed), Arc::clone(&stopping));
        let thread = thread::Builder::new()
            .name("stock-lease".into())
            .spawn(move || run(&local, &slot, fenced.as_ref(), tick, &stop))?;
        Ok(Self {
            stopping,
            committed,
            thread: Some(thread),
        })
    }
}

impl Drop for Fence {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        self.committed.close();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The thread: renews while [`holds`] says so; lets go once when it stops
/// saying so, and whenever a renewal finds the lease revoked.
pub(crate) fn run(
    local: &str,
    committed: &Committed,
    fenced: &dyn Fenced,
    tick: Duration,
    stopping: &AtomicBool,
) {
    let mut changes = u64::MAX;
    // Nothing is held before the first state that holds.
    let mut holding = false;
    loop {
        let now = Instant::now();
        let seen = committed.wait_change(changes, now.checked_add(tick).unwrap_or(now));
        changes = seen.changes;
        if seen.closed || stopping.load(Ordering::Acquire) {
            break;
        }
        match holds(&seen, local) {
            Ok(()) => {
                holding = true;
                fenced.renew_if_due(Instant::now());
            }
            Err(why) => {
                if holding {
                    oss_obs::warn!("stock member stops renewing its lease", why = why.why());
                    fenced.release(why);
                }
                holding = false;
            }
        }
        if fenced.take_revoked() {
            oss_obs::warn!(
                "stock member's lease revoked or lapsed",
                why = Release::Revoked.why()
            );
            fenced.release(Release::Revoked);
        }
    }
    fenced.release(Release::Stopping);
}

#[cfg(test)]
#[path = "fence_tests.rs"]
mod tests;
