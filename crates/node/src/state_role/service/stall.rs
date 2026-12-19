//! A replica stuck in its driver ([ADR 0909] P8): inside one batch, sync or
//! export longer than the stall setting with its disk finishing nothing. A
//! stuck replica turns calls away at once, and the node's watchdog has it
//! tell its group, once, that it is stuck.
//!
//! [ADR 0909]: ../../../../../docs/adr/0909-state-groups-sit-on-subsets-and-idle-groups-go-quiet.md

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use oss_state::wire::encode_msg;
use oss_state::{Msg, NodeId};

use super::{Outbound, Service, Shared};

/// The driver's phase, read from other threads.
pub(super) struct Phase {
    epoch: Instant,
    // Milliseconds from `epoch` to when the current batch or export began,
    // plus one; 0 between them.
    since: AtomicU64,
    // The same for the snapshot the pool is writing.
    writing: AtomicU64,
    own: NodeId,
    out: Arc<dyn Outbound>,
}

impl Phase {
    pub(super) fn new(own: NodeId, out: Arc<dyn Outbound>) -> Self {
        Self {
            epoch: Instant::now(),
            since: AtomicU64::new(0),
            writing: AtomicU64::new(0),
            own,
            out,
        }
    }

    // How long the driver has been in its current phase, or the pool in
    // writing the group's snapshot, whichever is longer; none when neither.
    fn busy(&self) -> Option<Duration> {
        let since = |at: &AtomicU64| {
            let at = at.load(Ordering::Acquire).checked_sub(1)?;
            Some(
                self.epoch
                    .elapsed()
                    .saturating_sub(Duration::from_millis(at)),
            )
        };
        since(&self.since).max(since(&self.writing))
    }

    // The pool starts or finishes writing the group's snapshot.
    pub(super) fn writing(&self, started: bool) {
        let at = if started { self.now_mark() } else { 0 };
        self.writing.store(at, Ordering::Release);
    }

    fn now_mark(&self) -> u64 {
        let ms = u64::try_from(self.epoch.elapsed().as_millis()).unwrap_or(u64::MAX - 1);
        ms.saturating_add(1)
    }
}

// Runs `f` (a batch or an export) as the driver's current phase.
pub(super) fn within<T>(shared: &Shared, f: impl FnOnce() -> T) -> T {
    let p = &shared.phase;
    p.since.store(p.now_mark(), Ordering::Release);
    #[cfg(test)]
    hang::wait(shared);
    let out = f();
    p.since.store(0, Ordering::Release);
    out
}

// Stuck: in one phase longer than `stall`, with the disk (when watched)
// finishing nothing for longer than `stall` either.
fn stuck_now(busy: Option<Duration>, disk_idle: Option<Duration>, stall: Duration) -> bool {
    busy.is_some_and(|b| b > stall) && disk_idle.is_none_or(|i| i > stall)
}

impl Service {
    /// Whether the driver has been inside one batch, sync or export longer
    /// than the stall setting with its disk finishing nothing meanwhile.
    pub fn stuck(&self) -> bool {
        let s = &self.shared.settings;
        let idle = s.disk_clock.as_ref().map(|c| c.idle());
        stuck_now(self.shared.phase.busy(), idle, s.stall)
    }

    /// Tells every other member of the group, through the senders and not
    /// the stuck driver, that this replica is stuck in
    /// `term`, the term it last reported; a quiet follower whose leader it
    /// is wakes.
    pub fn nudge(&self, term: u64) {
        let Some(members) = self.members() else {
            return;
        };
        let own = self.shared.phase.own;
        for id in members
            .voters
            .iter()
            .chain(members.learners.iter())
            .filter(|id| **id != own)
        {
            // ALLOC: one short message a member, at most nine.
            let mut body = Vec::new();
            encode_msg(&Msg::Stuck { term }, &mut body);
            self.shared.phase.out.send(*id, body);
        }
    }

    /// Holds the driver at the start of its next batch or export until
    /// [`Service::release`], as a hung disk would (a test's fault).
    #[cfg(test)]
    pub(crate) fn hang(&self) {
        hang::set(&self.shared, true);
    }

    /// Lets a held driver go on.
    #[cfg(test)]
    pub(crate) fn release(&self) {
        hang::set(&self.shared, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_phase_whose_disk_keeps_working_is_not_stuck() {
        let s = Duration::from_secs(5);
        let (long, short) = (Some(Duration::from_secs(6)), Some(Duration::from_secs(1)));
        // Between phases, or in a short one: never.
        assert!(!stuck_now(None, long, s));
        assert!(!stuck_now(short, long, s));
        // A long snapshot or export still writing: not stuck.
        assert!(!stuck_now(long, short, s));
        // A long phase with the disk silent, or with no disk watched: stuck.
        assert!(stuck_now(long, long, s));
        assert!(stuck_now(long, None, s));
    }
}

#[cfg(test)]
mod hang {
    use std::collections::HashSet;
    use std::sync::{Mutex, PoisonError};

    use super::Shared;

    // The services held, by address.
    static HELD: Mutex<Option<HashSet<usize>>> = Mutex::new(None);

    fn key(shared: &Shared) -> usize {
        std::ptr::from_ref(shared) as usize
    }

    pub(super) fn set(shared: &Shared, on: bool) {
        let mut held = HELD.lock().unwrap_or_else(PoisonError::into_inner);
        let set = held.get_or_insert_with(HashSet::new);
        if on {
            set.insert(key(shared));
        } else {
            set.remove(&key(shared));
        }
    }

    pub(super) fn wait(shared: &Shared) {
        let held = || {
            HELD.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_ref()
                .is_some_and(|s| s.contains(&key(shared)))
        };
        while held() && !shared.stop.load(std::sync::atomic::Ordering::SeqCst) {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}
