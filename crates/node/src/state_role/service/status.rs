//! What a replica tells the node about itself: its status and its
//! configuration.

use std::sync::PoisonError;
use std::sync::atomic::Ordering;

use oss_state::NodeId;
use oss_state::raft::Raft;

use super::{Outbound, Shared};

/// What a replica reports about itself, for health and metrics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Status {
    /// Whether it leads.
    pub leader: bool,
    /// Its term.
    pub term: u64,
    /// The last log index it applied.
    pub applied: u64,
    /// The last log index a snapshot covers.
    pub snapshot: u64,
    /// Whether the group is quiet ([ADR 0909] P5): no heartbeats sent or
    /// awaited until something wakes it.
    ///
    /// [ADR 0909]: ../../../../docs/adr/0909-state-groups-sit-on-subsets-and-idle-groups-go-quiet.md
    pub quiet: bool,
}

// Remembers the voters of a configuration and tells the outbound side.
pub(super) fn report(
    shared: &Shared,
    out: &dyn Outbound,
    m: &oss_state::members::Members,
    own: NodeId,
) {
    *shared.voters.lock().unwrap_or_else(PoisonError::into_inner) =
        m.voters.iter().copied().collect();
    *shared
        .members
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = Some(m.clone());
    out.members(m, own);
}

// Whether a quiet replica should hear that its leader's node left the
// fleet ([ADR 0909] P5): nothing else wakes a quiet follower.
//
// [ADR 0909]: ../../../../../docs/adr/0909-state-groups-sit-on-subsets-and-idle-groups-go-quiet.md
pub(super) fn leader_gone(raft: &Raft, own: NodeId, out: &dyn Outbound) -> bool {
    raft.quiet() && raft.leader().is_some_and(|l| l != own && !out.present(l))
}

// Stores what the replica reports after a batch.
pub(super) fn publish(shared: &Shared, raft: &Raft) {
    let values = [
        u64::from(raft.role() == oss_state::Role::Leader),
        raft.term(),
        raft.applied_index(),
        raft.snapshot_index(),
        u64::from(raft.quiet()),
    ];
    for (slot, v) in shared.status.iter().zip(values) {
        slot.store(v, Ordering::Relaxed);
    }
}
