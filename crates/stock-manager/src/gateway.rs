//! The state a cluster-manager-eligible node starts from: the Java's
//! `GatewayMetaState.prepareInitialClusterState`.
//!
//! What the disk kept gains the state-not-recovered block and the local
//! node as its only node, so a manager elected on it knows the routing is
//! not known and runs the gateway's recovery first. The Java's last step,
//! blocks recovered from index settings, is the recovery's.

use oss_stock_cluster_state::blocks::ClusterBlock;
use oss_stock_cluster_state::{ClusterState, DiscoveryNodes, Map, Set};
use oss_transport::node::DiscoveryNode;

/// `GatewayService.STATE_NOT_RECOVERED_BLOCK`'s id.
pub const STATE_NOT_RECOVERED_BLOCK_ID: i32 = 1;

/// `NoClusterManagerBlockService.NO_CLUSTER_MANAGER_BLOCK_ID`.
pub const NO_CLUSTER_MANAGER_BLOCK_ID: i32 = 2;

/// `GatewayService.STATE_NOT_RECOVERED_BLOCK`: retryable, persistence
/// off, `SERVICE_UNAVAILABLE`, at every level.
pub fn state_not_recovered_block() -> ClusterBlock {
    ClusterBlock {
        id: STATE_NOT_RECOVERED_BLOCK_ID,
        uuid: None,
        description: "state not recovered / initialized".into(),
        levels: vec![0, 1, 2, 3, 4],
        retryable: true,
        disable_state_persistence: true,
        status: "SERVICE_UNAVAILABLE".into(),
        allow_release_resources: false,
    }
}

/// Whether `state` holds a global block of `id`.
pub fn has_global_block(state: &ClusterState, id: i32) -> bool {
    state
        .blocks
        .global
        .as_slice()
        .iter()
        .any(|block| block.id == id)
}

/// `state` with the global blocks of `id` removed.
pub fn without_global_block(mut state: ClusterState, id: i32) -> ClusterState {
    if has_global_block(&state, id) {
        // ALLOC: the global blocks, a handful.
        let kept: Vec<ClusterBlock> = state
            .blocks
            .global
            .as_slice()
            .iter()
            .filter(|block| block.id != id)
            .cloned()
            .collect();
        state.blocks.global = Set::from_vec(kept);
    }
    state
}

/// The state the persisted one gives at start: the state-not-recovered
/// block added, and `local` as the only node, with no manager.
pub fn prepare_initial_state(mut state: ClusterState, local: &DiscoveryNode) -> ClusterState {
    if !has_global_block(&state, STATE_NOT_RECOVERED_BLOCK_ID) {
        // ALLOC: the global blocks and one more.
        let mut blocks = state.blocks.global.as_slice().to_vec();
        blocks.push(state_not_recovered_block());
        state.blocks.global = Set::from_vec(blocks);
    }
    let mut nodes = Map::new();
    nodes.insert(local.id.clone(), local.clone());
    state.nodes = DiscoveryNodes {
        cluster_manager: None,
        nodes,
    };
    state
}
