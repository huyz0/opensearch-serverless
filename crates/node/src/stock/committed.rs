//! The last cluster state the member applied, shared with the parts of the
//! node that act on it (the data plane, the REST front): the coordination
//! thread sets it once a state is applied and when the manager it follows
//! changes; readers take it or wait for a newer one.

use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Instant;

use oss_stock_cluster_state::ClusterState;

/// What the slot holds.
#[derive(Default)]
struct Slot {
    state: Option<Arc<ClusterState>>,
    leader: Option<String>,
    closed: bool,
    /// Counts every change, so a waiter sees a change of `following` as
    /// well as a new state.
    changes: u64,
}

/// The applied state, and the manager the member follows now.
#[derive(Default)]
pub(crate) struct Committed {
    slot: Mutex<Slot>,
    changed: Condvar,
}

/// One look at the slot.
#[derive(Clone)]
pub(crate) struct Seen {
    /// The last state applied, if any.
    pub(crate) state: Option<Arc<ClusterState>>,
    /// The id of the manager the member follows, while it follows one.
    pub(crate) leader: Option<String>,
    /// Whether the member is stopping: nothing newer comes.
    pub(crate) closed: bool,
    /// The slot's change count when seen.
    pub(crate) changes: u64,
}

impl Committed {
    /// The last state applied, if any.
    #[cfg_attr(not(test), expect(dead_code, reason = "the REST front reads it"))]
    pub(crate) fn get(&self) -> Option<Arc<ClusterState>> {
        self.lock().state.clone()
    }

    /// The last state applied once its version is above `version`, or the
    /// one there at `deadline`.
    #[cfg_attr(not(test), expect(dead_code, reason = "the REST front reads it"))]
    pub(crate) fn wait_newer(
        &self,
        version: Option<i64>,
        deadline: Instant,
    ) -> Option<Arc<ClusterState>> {
        let mut slot = self.lock();
        loop {
            let newer = slot
                .state
                .as_ref()
                .is_some_and(|s| version.is_none_or(|v| s.version > v));
            let now = Instant::now();
            if newer || slot.closed || now >= deadline {
                return slot.state.clone();
            }
            slot = self
                .changed
                .wait_timeout(slot, deadline.saturating_duration_since(now))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// The slot once it changed after `changes`, or as it is at `deadline`.
    /// `u64::MAX` is no change seen: the slot as it is now.
    pub(crate) fn wait_change(&self, changes: u64, deadline: Instant) -> Seen {
        let mut slot = self.lock();
        loop {
            let now = Instant::now();
            if changes == u64::MAX || slot.changes != changes || slot.closed || now >= deadline {
                return Seen {
                    state: slot.state.clone(),
                    leader: slot.leader.clone(),
                    closed: slot.closed,
                    changes: slot.changes,
                };
            }
            slot = self
                .changed
                .wait_timeout(slot, deadline.saturating_duration_since(now))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// Sets the state applied.
    pub(crate) fn applied(&self, state: Arc<ClusterState>) {
        self.change(|slot| slot.state = Some(state));
    }

    /// Sets the id of the manager the member follows, `None` when it
    /// follows none.
    pub(crate) fn following(&self, leader: Option<String>) {
        self.change(|slot| slot.leader = leader);
    }

    /// Marks the member stopping and wakes every waiter.
    pub(crate) fn close(&self) {
        self.change(|slot| slot.closed = true);
    }

    /// Whether the member is stopping.
    pub(crate) fn is_closed(&self) -> bool {
        self.lock().closed
    }

    fn change(&self, set: impl FnOnce(&mut Slot)) {
        let mut slot = self.lock();
        set(&mut slot);
        slot.changes = slot.changes.wrapping_add(1);
        drop(slot);
        self.changed.notify_all();
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Slot> {
        self.slot.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
#[path = "committed_tests.rs"]
mod tests;
