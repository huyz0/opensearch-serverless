//! The live members as the node's lease thread last saw them, and whether
//! each serves `ebs` indices (docs/specs/ebs-accept): read by the sweeps,
//! the reclaim drain, a create and a writer's open, with no request.

use std::sync::{Arc, Mutex, PoisonError};

use oss_format::NodeLease;

/// The live members, as the node's lease thread last saw them.
#[derive(Default, Debug)]
pub struct LiveLeases(Mutex<Arc<[NodeLease]>>);

impl LiveLeases {
    /// Replaces the members.
    pub fn set(&self, live: Arc<[NodeLease]>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = live;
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
        Arc::clone(&self.0.lock().unwrap_or_else(PoisonError::into_inner))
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
