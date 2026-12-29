//! The live members as the node's lease thread last saw them, and whether
//! each serves `ebs` indices (docs/specs/ebs-accept): read by the sweeps,
//! the reclaim drain, a create and a writer's open, with no request.

use std::sync::{Arc, Mutex, PoisonError};

use oss_format::NodeLease;

/// What a watcher is told when the members change: those before, and
/// those now.
pub type Watcher = Box<dyn Fn(&[NodeLease], &[NodeLease]) + Send + Sync>;

/// The live members, as the node's lease thread last saw them.
#[derive(Default)]
pub struct LiveLeases {
    live: Mutex<Arc<[NodeLease]>>,
    /// Told after each set that changed which processes are live. Each
    /// must be quick: it runs on the thread that sets the members.
    watchers: Mutex<Vec<Watcher>>,
}

impl std::fmt::Debug for LiveLeases {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveLeases")
            .field("live", &self.get())
            .finish_non_exhaustive()
    }
}

impl LiveLeases {
    /// Replaces the members, and tells each watcher when the processes
    /// live changed.
    pub fn set(&self, live: Arc<[NodeLease]>) {
        let was = std::mem::replace(
            &mut *self.live.lock().unwrap_or_else(PoisonError::into_inner),
            Arc::clone(&live),
        );
        if processes(&was) == processes(&live) {
            return;
        }
        for watcher in self
            .watchers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
        {
            watcher(&was, &live);
        }
    }

    /// Adds `watcher`, told after each change of the live processes.
    pub fn watch(&self, watcher: Watcher) {
        self.watchers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            // ALLOC: one watcher a subsystem that watches, fixed at boot.
            .push(watcher);
    }

    /// Whether `node_id` ranks first among the live members for `role`: the
    /// one node of the fleet that runs a job named `role`. False while no
    /// refresh has been seen, so a node that has just booted asks for nothing.
    pub fn designated(&self, role: &str, node_id: &str) -> bool {
        let live = self.get();
        oss_cluster::placement::reapers_for(role, live.iter(), 1).contains(&node_id)
    }

    /// The members last set.
    pub(crate) fn get(&self) -> Arc<[NodeLease]> {
        Arc::clone(&self.live.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Why a live member keeps an `ebs` index from being served: the
    /// first whose lease does not name the capability, which would read
    /// the index's segments from an object store that does not hold them.
    /// `None` when every member last set serves `ebs`, or none was set yet.
    #[must_use]
    pub fn lacking_ebs(&self) -> Option<String> {
        lacking_ebs(&self.get())
    }
}

/// Why one of `live` keeps an `ebs` index from being served, or `None`.
pub(crate) fn lacking_ebs(live: &[NodeLease]) -> Option<String> {
    live.iter().find(|l| !l.caps.ebs).map(|l| {
        // ALLOC: refusal path; one message.
        format!(
            "node [{}] (build [{}]) does not serve ebs indices",
            l.node_id,
            l.version.as_deref().unwrap_or("unknown")
        )
    })
}

/// The (node, ephemeral id) of each of `members`, sorted.
fn processes(members: &[NodeLease]) -> Vec<(&str, &str)> {
    // ALLOC: one pair a member, bounded by the fleet.
    let mut pairs: Vec<(&str, &str)> = members
        .iter()
        .map(|l| (l.node_id.as_str(), l.ephemeral_id.as_str()))
        .collect();
    pairs.sort_unstable();
    pairs
}
