//! The state a Java node applies when it loses its cluster manager
//! (`Coordinator.clusterStateWithNoClusterManagerBlock`).

use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::blocks::ClusterBlock;

/// `NoClusterManagerBlockService.NO_CLUSTER_MANAGER_BLOCK_ID`.
const BLOCK_ID: i32 = 2;
/// `ClusterBlockLevel` ordinals.
const READ: i32 = 0;
const WRITE: i32 = 1;
const METADATA_READ: i32 = 2;
const METADATA_WRITE: i32 = 3;
const CREATE_INDEX: i32 = 4;

/// The block `cluster.no_cluster_manager_block` (falling back to the
/// deprecated `cluster.no_master_block`, then `metadata_write`) names, read
/// from the cluster settings, transient over persistent.
fn block(state: &ClusterState) -> ClusterBlock {
    let metadata = &state.metadata;
    let value = [
        "cluster.no_cluster_manager_block",
        "cluster.no_master_block",
    ]
    .iter()
    .find_map(|key| {
        metadata
            .transient_settings
            .get(key)
            .or_else(|| metadata.persistent_settings.get(key))
    })
    .unwrap_or("metadata_write");
    let (levels, disable_state_persistence) = match value {
        "all" => (
            vec![READ, WRITE, METADATA_READ, METADATA_WRITE, CREATE_INDEX],
            true,
        ),
        "write" => (vec![WRITE, METADATA_WRITE], false),
        _ => (vec![METADATA_WRITE], false),
    };
    ClusterBlock {
        id: BLOCK_ID,
        uuid: None,
        description: "no cluster-manager".to_owned(),
        levels,
        retryable: true,
        disable_state_persistence,
        status: "SERVICE_UNAVAILABLE".to_owned(),
        allow_release_resources: false,
    }
}

/// `state` with no cluster manager and the no-cluster-manager block, or
/// none when it names no manager already.
pub(crate) fn without_manager(state: &ClusterState) -> Option<ClusterState> {
    state.nodes.cluster_manager.as_ref()?;
    let mut without = state.clone();
    without.nodes.cluster_manager = None;
    let block = block(state);
    // ALLOC: the global blocks plus one, per read while no manager is followed.
    let mut global: Vec<ClusterBlock> = without.blocks.global.as_slice().to_vec();
    global.retain(|b| b.id != BLOCK_ID);
    global.push(block);
    without.blocks.global = oss_stock_cluster_state::Set::from_vec(global);
    Some(without)
}

#[cfg(test)]
mod tests {
    use super::super::rest::health::compute::tests::recorded;
    use super::without_manager;

    #[test]
    fn a_lost_manager_reads_as_the_recorded_state_without_one() {
        // State 50 is what the Java node applied when its manager left
        // (after state 49): no manager, block 2 at metadata_write.
        let before = recorded(49);
        let after = recorded(50);
        let without = without_manager(&before).expect("49 names a manager");
        assert_eq!(without.nodes.cluster_manager, None);
        assert_eq!(without.blocks.global, after.blocks.global);
        assert!(without_manager(&after).is_none());
    }
}
