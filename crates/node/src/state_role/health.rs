//! What a node reports of its state groups: how many are down (their driver
//! failed and the supervisor has not yet opened them again), for how long
//! the longest has been, and how many restarts happened. Report only: the
//! node stays ready, because a group down on this node leaves the other
//! replicas their quorum, and a node-wide unready would drop roles that
//! share the process. It also counts the watches the groups hold.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Instant;

/// The state groups' health on one node.
#[derive(Default)]
pub struct Health {
    down: Mutex<HashMap<u64, Instant>>,
    restarts: AtomicU64,
    // The groups whose held watches are counted.
    groups: Weak<super::groups::GroupSet>,
}

/// A reading of [`Health`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Reading {
    /// Groups down now.
    pub down: usize,
    /// Milliseconds the longest down group has been down.
    pub longest_down_ms: u64,
    /// Groups opened again since the node started.
    pub restarts: u64,
    /// Watches the groups' drivers hold now.
    pub watchers: u64,
}

impl Health {
    /// The health of `groups`, counting the watches they hold.
    #[must_use]
    pub fn watching(groups: &Arc<super::groups::GroupSet>) -> Self {
        Self {
            groups: Arc::downgrade(groups),
            ..Self::default()
        }
    }

    /// `group` went down now (a repeat keeps the first time).
    pub fn went_down(&self, group: u64) {
        self.down
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(group)
            .or_insert_with(Instant::now);
    }

    /// `group` is running again: counted as a restart.
    pub fn restarted(&self, group: u64) {
        if self.forget(group) {
            self.restarts.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// `group` is no longer down for another reason (started elsewhere or
    /// dropped): not a restart.
    pub fn forget(&self, group: u64) -> bool {
        self.down
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&group)
            .is_some()
    }

    /// The counts now.
    #[must_use]
    pub fn read(&self) -> Reading {
        let down = self.down.lock().unwrap_or_else(PoisonError::into_inner);
        let longest = down.values().map(Instant::elapsed).max();
        Reading {
            down: down.len(),
            longest_down_ms: longest
                .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX)),
            restarts: self.restarts.load(Ordering::Relaxed),
            watchers: self.groups.upgrade().map_or(0, |groups| {
                groups
                    .ids()
                    .into_iter()
                    .filter_map(|id| groups.get(id)?.slot.get())
                    .map(|s| s.watchers())
                    .sum()
            }),
        }
    }

    /// The reading as a JSON object.
    #[must_use]
    pub fn json(&self) -> String {
        let r = self.read();
        // ALLOC: one stats line a read.
        format!(
            "{{\"down\":{},\"longest_down_ms\":{},\"restarts\":{},\"watchers\":{}}}",
            r.down, r.longest_down_ms, r.restarts, r.watchers
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_group_down_is_counted_until_it_restarts() {
        let h = Health::default();
        assert_eq!(h.read(), Reading::default());
        h.went_down(2);
        std::thread::sleep(std::time::Duration::from_millis(20));
        // A repeat keeps the first time.
        h.went_down(2);
        h.went_down(3);
        let r = h.read();
        assert_eq!((r.down, r.restarts), (2, 0));
        assert!(r.longest_down_ms >= 20);
        h.restarted(2);
        h.forget(3);
        h.restarted(9);
        assert_eq!(
            h.read(),
            Reading {
                down: 0,
                longest_down_ms: 0,
                restarts: 1,
                watchers: 0,
            }
        );
        assert_eq!(
            h.json(),
            "{\"down\":0,\"longest_down_ms\":0,\"restarts\":1,\"watchers\":0}"
        );
    }
}
