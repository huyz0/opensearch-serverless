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
pub mod filter;
pub mod max_retry;
pub mod node_filters;
pub mod replica_after_primary;
pub mod same_shard;

use crate::allocation::{DebugMode, RoutingAllocation};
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
}

/// `AllocationDeciders`: the deciders in order.
pub struct Deciders {
    deciders: Vec<Box<dyn Decider>>,
}

impl Deciders {
    /// The given deciders, asked in this order.
    pub fn new(deciders: Vec<Box<dyn Decider>>) -> Self {
        Self { deciders }
    }

    /// The deciders ported so far, in `ClusterModule`'s order, built from
    /// `settings` (the cluster settings a round reads).
    pub fn stock() -> Self {
        Self::new(vec![
            Box::new(max_retry::MaxRetry),
            Box::new(replica_after_primary::ReplicaAfterPrimaryActive),
            Box::new(filter::Filter),
            Box::new(same_shard::SameShard),
            Box::new(awareness::Awareness),
        ])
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

    fn combine(
        &self,
        round: &RoutingAllocation<'_>,
        ask: impl Fn(&dyn Decider) -> Answer,
    ) -> Answer {
        let mut kept = Vec::new();
        for decider in &self.deciders {
            let decision = ask(decider.as_ref())?;
            if decision.is_bare_no() {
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

#[cfg(test)]
mod tests;
