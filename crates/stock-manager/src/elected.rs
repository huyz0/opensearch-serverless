//! The state a newly elected cluster manager publishes first: the Java's
//! `JoinHelper` term update with `JoinTaskExecutor`'s
//! `becomeClusterManagerAndTrimConflictingNodes`, then the versions
//! `ClusterManagerService.patchVersions` moves.
//!
//! The term goes into the coordination metadata, the local node becomes
//! the manager, joiners are added and the no-cluster-manager block goes.
//! Unlike the Java, a joiner that conflicts with a known node (the same
//! id with another ephemeral id, or the same address) is not swapped in:
//! removing a node unassigns its shards, which is the allocation
//! service's. The known entry stays, the conflict is reported, and the
//! next Java manager settles it.

use oss_stock_cluster_state::ClusterState;
use oss_transport::node::DiscoveryNode;

use crate::gateway::{NO_CLUSTER_MANAGER_BLOCK_ID, without_global_block};

/// The first state of a manager elected in `term`.
#[derive(Debug, Clone)]
pub struct Elected {
    /// The state to publish.
    pub state: ClusterState,
    /// Joiners left out because they conflict with a known node.
    pub conflicts: Vec<DiscoveryNode>,
}

/// Builds the first state from `last_accepted` for `local`, elected in
/// `term` by `joiners`. `state_uuid` is fresh, as the Java draws a random
/// one for every new version.
pub fn elected_state(
    last_accepted: &ClusterState,
    local: &DiscoveryNode,
    term: i64,
    joiners: &[DiscoveryNode],
    state_uuid: String,
) -> Elected {
    // ALLOC: one copy of the last accepted state, as the Java builds one.
    let mut state = without_global_block(last_accepted.clone(), NO_CLUSTER_MANAGER_BLOCK_ID);
    let nodes = &mut state.nodes;
    // The local entry is this process's, never a stale one.
    nodes.nodes.insert(local.id.clone(), local.clone());
    nodes.cluster_manager = Some(local.id.clone());
    // ALLOC: at most one entry per joiner.
    let mut conflicts = Vec::new();
    for joiner in joiners {
        if joiner.id == local.id {
            continue;
        }
        // `DiscoveryNode.equals` compares the ephemeral id alone.
        let conflict = nodes.nodes.iter().any(|(id, known)| {
            (id == &joiner.id || known.address == joiner.address)
                && known.ephemeral_id != joiner.ephemeral_id
        });
        if conflict {
            conflicts.push(joiner.clone());
        } else if !nodes.nodes.contains_key(&joiner.id) {
            nodes.nodes.insert(joiner.id.clone(), joiner.clone());
        }
    }
    state.metadata.coordination.term = term;
    state.metadata.version = state.metadata.version.saturating_add(1);
    state.version = state.version.saturating_add(1);
    state.state_uuid = state_uuid;
    Elected { state, conflicts }
}
