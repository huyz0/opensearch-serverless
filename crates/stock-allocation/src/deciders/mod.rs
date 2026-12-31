//! `AllocationDecider` and `AllocationDeciders`: may a copy go to, or stay
//! on, a node.
//!
//! Ported from `routing/allocation/decider/AllocationDecider.java` and
//! `AllocationDeciders.java` at 3.10.0. A decider answers `ALWAYS` for
//! what it does not judge. The composite asks each decider in order;
//! unless the round debugs, the first bare `NO` is the answer. Otherwise
//! it keeps every answer but `ALWAYS`, and yes answers only in the `On`
//! mode.

pub mod awareness;
pub mod cluster_rebalance;
mod composite;
pub mod concurrent_rebalance;
pub mod concurrent_recoveries;
pub mod deployment;
pub(crate) mod disk_settings;
pub mod disk_threshold;
pub mod enable;
pub mod filter;
pub(crate) mod filter_groups;
pub mod max_retry;
pub mod node_filters;
pub mod node_load;
pub mod node_version;
pub(crate) mod pool;
pub mod rebalance_only_when_active;
pub mod remote_store_migration;
pub mod replica_after_primary;
pub mod resize;
pub mod restore_in_progress;
pub mod same_shard;
pub mod search_replica;
pub(crate) mod setting;
pub mod shards_limit;
pub mod snapshot_in_progress;
pub mod target_pool;
pub mod throttling;

use oss_stock_cluster_state::metadata::index::IndexMetadata;
use oss_transport::node::DiscoveryNode;

pub use self::composite::Deciders;
use crate::allocation::RoutingAllocation;
use crate::copy::Copy;
use crate::decision::{Decision, Kind};
use crate::error::AllocationError;
use crate::nodes::RoutingNode;

/// What a decider answers.
pub type Answer = Result<Decision, AllocationError>;

/// `AllocationDecider`: every question defaults to `ALWAYS`.
pub trait Decider: Send + Sync {
    /// `canAllocate(shard, node, allocation)`.
    fn can_allocate_on(
        &self,
        _copy: &Copy,
        _node: &RoutingNode,
        _round: &RoutingAllocation<'_>,
    ) -> Answer {
        Ok(Decision::Always)
    }

    /// `canRemain(shard, node, allocation)`.
    fn can_remain(
        &self,
        _copy: &Copy,
        _node: &RoutingNode,
        _round: &RoutingAllocation<'_>,
    ) -> Answer {
        Ok(Decision::Always)
    }

    /// `canAllocate(shard, allocation)`: on no node in particular.
    fn can_allocate(&self, _copy: &Copy, _round: &RoutingAllocation<'_>) -> Answer {
        Ok(Decision::Always)
    }

    /// `canRebalance(shard, allocation)`.
    fn can_rebalance_copy(&self, _copy: &Copy, _round: &RoutingAllocation<'_>) -> Answer {
        Ok(Decision::Always)
    }

    /// `canRebalance(allocation)`: may the round rebalance at all.
    fn can_rebalance(&self, _round: &RoutingAllocation<'_>) -> Answer {
        Ok(Decision::Always)
    }

    /// `canAllocate(indexMetadata, node, allocation)`.
    fn can_allocate_index_on(
        &self,
        _index: &IndexMetadata,
        _node: &RoutingNode,
        _round: &RoutingAllocation<'_>,
    ) -> Answer {
        Ok(Decision::Always)
    }

    /// `shouldAutoExpandToNode(indexMetadata, node, allocation)`.
    fn should_auto_expand_to_node(
        &self,
        _index: &IndexMetadata,
        _node: &DiscoveryNode,
        _round: &RoutingAllocation<'_>,
    ) -> Answer {
        Ok(Decision::Always)
    }

    /// `canForceAllocatePrimary`: by default the decider's own
    /// `canAllocate`, with a no turned into a yes.
    fn can_force_allocate_primary(
        &self,
        copy: &Copy,
        node: &RoutingNode,
        round: &RoutingAllocation<'_>,
    ) -> Answer {
        let decision = self.can_allocate_on(copy, node, round)?;
        if decision.kind() != Kind::No {
            return Ok(decision);
        }
        Ok(
            round.decision_maybe_labelled(Kind::Yes, decision.label(), || {
                format!(
                    "primary shard [{}] allowed to force allocate on node [{}]",
                    copy.shard, node.id
                )
            }),
        )
    }

    /// `canMoveAway(shard, allocation)`.
    fn can_move_away(&self, _copy: &Copy, _round: &RoutingAllocation<'_>) -> Answer {
        Ok(Decision::Always)
    }

    /// `canMoveAnyShard(allocation)`.
    fn can_move_any_shard(&self, _round: &RoutingAllocation<'_>) -> Answer {
        Ok(Decision::Always)
    }

    /// `canAllocateAnyShardToNode(node, allocation)`.
    fn can_allocate_any_shard_to_node(
        &self,
        _node: &RoutingNode,
        _round: &RoutingAllocation<'_>,
    ) -> Answer {
        Ok(Decision::Always)
    }
}

/// `ClusterModule`'s deciders in its order, but for the warm disk threshold (remote-capable indices are refused); each reads its
/// settings from the round.
pub(crate) fn stock() -> Vec<Box<dyn Decider>> {
    vec![
        Box::new(max_retry::MaxRetry),
        Box::new(resize::Resize),
        Box::new(replica_after_primary::ReplicaAfterPrimaryActive),
        Box::new(rebalance_only_when_active::RebalanceOnlyWhenActive),
        Box::new(cluster_rebalance::ClusterRebalance),
        Box::new(concurrent_rebalance::ConcurrentRebalance),
        Box::new(concurrent_recoveries::ConcurrentRecoveries),
        Box::new(enable::Enable),
        Box::new(node_version::NodeVersion),
        Box::new(snapshot_in_progress::SnapshotInProgress),
        Box::new(restore_in_progress::RestoreInProgress),
        Box::new(filter::Filter),
        Box::new(search_replica::SearchReplica),
        Box::new(same_shard::SameShard),
        Box::new(disk_threshold::DiskThreshold),
        Box::new(throttling::Throttling),
        Box::new(shards_limit::ShardsLimit),
        Box::new(awareness::Awareness),
        Box::new(node_load::NodeLoad),
        Box::new(target_pool::TargetPool),
        Box::new(deployment::Deployment),
        Box::new(remote_store_migration::RemoteStoreMigration),
    ]
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod settings_tests;
