//! `AllocationDeciders`: asks each decider in order and combines the
//! answers. Unless the round debugs, the first bare `NO` is the answer
//! (any no or throttle for the move and any-shard questions); otherwise
//! it keeps every answer but `ALWAYS`, and yes answers only in the `On`
//! mode.

use oss_stock_cluster_state::metadata::index::IndexMetadata;
use oss_transport::node::DiscoveryNode;

use super::{Answer, Decider};
use crate::allocation::{DebugMode, RoutingAllocation};
use crate::copy::Copy;
use crate::decision::{Decision, Kind};
use crate::nodes::RoutingNode;

/// `AllocationDeciders`: the deciders in order.
pub struct Deciders {
    deciders: Vec<Box<dyn Decider>>,
}

impl Deciders {
    /// The given deciders, asked in this order.
    pub fn new(deciders: Vec<Box<dyn Decider>>) -> Self {
        Self { deciders }
    }

    /// The deciders ported so far, in `ClusterModule`'s order; each reads
    /// its settings from the round.
    pub fn stock() -> Self {
        Self::new(super::stock())
    }

    /// `canAllocate(shard, node, allocation)`.
    ///
    /// # Errors
    ///
    /// A decider's error, such as an index missing from the metadata.
    pub fn can_allocate_on(
        &self,
        copy: &Copy,
        node: &RoutingNode,
        round: &RoutingAllocation<'_>,
    ) -> Answer {
        if round.ignores(&copy.shard, &node.id) {
            return Ok(Decision::NO);
        }
        self.combine(round, |d| d.can_allocate_on(copy, node, round))
    }

    /// `canRemain(shard, node, allocation)`.
    ///
    /// # Errors
    ///
    /// A decider's error.
    pub fn can_remain(
        &self,
        copy: &Copy,
        node: &RoutingNode,
        round: &RoutingAllocation<'_>,
    ) -> Answer {
        if round.ignores(&copy.shard, &node.id) {
            return Ok(Decision::NO);
        }
        self.combine(round, |d| d.can_remain(copy, node, round))
    }

    /// `canAllocate(shard, allocation)`.
    ///
    /// # Errors
    ///
    /// A decider's error.
    pub fn can_allocate(&self, copy: &Copy, round: &RoutingAllocation<'_>) -> Answer {
        self.combine(round, |d| d.can_allocate(copy, round))
    }

    /// `canRebalance(shard, allocation)`.
    ///
    /// # Errors
    ///
    /// A decider's error.
    pub fn can_rebalance_copy(&self, copy: &Copy, round: &RoutingAllocation<'_>) -> Answer {
        self.combine(round, |d| d.can_rebalance_copy(copy, round))
    }

    /// `canRebalance(allocation)`.
    ///
    /// # Errors
    ///
    /// A decider's error.
    pub fn can_rebalance(&self, round: &RoutingAllocation<'_>) -> Answer {
        self.combine(round, |d| d.can_rebalance(round))
    }

    /// `canAllocate(indexMetadata, node, allocation)`.
    ///
    /// # Errors
    ///
    /// A decider's error.
    pub fn can_allocate_index_on(
        &self,
        index: &IndexMetadata,
        node: &RoutingNode,
        round: &RoutingAllocation<'_>,
    ) -> Answer {
        self.combine(round, |d| d.can_allocate_index_on(index, node, round))
    }

    /// `shouldAutoExpandToNode(indexMetadata, node, allocation)`.
    ///
    /// # Errors
    ///
    /// A decider's error.
    pub fn should_auto_expand_to_node(
        &self,
        index: &IndexMetadata,
        node: &DiscoveryNode,
        round: &RoutingAllocation<'_>,
    ) -> Answer {
        self.combine(round, |d| d.should_auto_expand_to_node(index, node, round))
    }

    /// `canForceAllocatePrimary(shard, node, allocation)`.
    ///
    /// # Errors
    ///
    /// A decider's error.
    pub fn can_force_allocate_primary(
        &self,
        copy: &Copy,
        node: &RoutingNode,
        round: &RoutingAllocation<'_>,
    ) -> Answer {
        if round.ignores(&copy.shard, &node.id) {
            return Ok(Decision::NO);
        }
        self.combine(round, |d| d.can_force_allocate_primary(copy, node, round))
    }

    /// `canAllocateAnyShardToNode(node, allocation)`: stops at any no or
    /// throttle.
    ///
    /// # Errors
    ///
    /// A decider's error.
    pub fn can_allocate_any_shard_to_node(
        &self,
        node: &RoutingNode,
        round: &RoutingAllocation<'_>,
    ) -> Answer {
        self.combine_preempting(round, |d| d.can_allocate_any_shard_to_node(node, round))
    }

    /// `canMoveAway(shard, allocation)`: stops at any no or throttle.
    ///
    /// # Errors
    ///
    /// A decider's error.
    pub fn can_move_away(&self, copy: &Copy, round: &RoutingAllocation<'_>) -> Answer {
        self.combine_preempting(round, |d| d.can_move_away(copy, round))
    }

    /// `canMoveAnyShard(allocation)`: stops at any no or throttle.
    ///
    /// # Errors
    ///
    /// A decider's error.
    pub fn can_move_any_shard(&self, round: &RoutingAllocation<'_>) -> Answer {
        self.combine_preempting(round, |d| d.can_move_any_shard(round))
    }

    fn combine(
        &self,
        round: &RoutingAllocation<'_>,
        ask: impl Fn(&dyn Decider) -> Answer,
    ) -> Answer {
        self.combine_until(round, Decision::is_bare_no, ask)
    }

    /// `combine`, stopping at any no or throttle (`canPreemptivelyReturn`).
    fn combine_preempting(
        &self,
        round: &RoutingAllocation<'_>,
        ask: impl Fn(&dyn Decider) -> Answer,
    ) -> Answer {
        self.combine_until(round, |d| d.kind() != Kind::Yes, ask)
    }

    fn combine_until(
        &self,
        round: &RoutingAllocation<'_>,
        stops: impl Fn(&Decision) -> bool,
        ask: impl Fn(&dyn Decider) -> Answer,
    ) -> Answer {
        let mut kept = Vec::new();
        for decider in &self.deciders {
            let decision = ask(decider.as_ref())?;
            if stops(&decision) {
                if !round.debugging() {
                    return Ok(decision);
                }
                // ALLOC: one entry per decider, debugging only.
                kept.push(decision);
            } else if decision != Decision::Always
                && (round.debug() == DebugMode::On || decision.kind() != Kind::Yes)
            {
                // ALLOC: one entry per decider that did not say yes.
                kept.push(decision);
            }
        }
        Ok(Decision::Multi(kept))
    }
}
