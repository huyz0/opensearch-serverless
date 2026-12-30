//! `SearchReplicaAllocationDecider`: search replicas only on search
//! nodes, and every other copy only off them.

use super::{Answer, Decider};
use crate::allocation::{RoutingAllocation, is_search_node};
use crate::copy::Copy;
use crate::decision::{Decision, Kind};
use crate::nodes::RoutingNode;
use crate::summary::copy_summary;

const NAME: &str = "search_replica_allocation";

/// The decider.
pub struct SearchReplica;

impl Decider for SearchReplica {
    fn can_allocate_on(
        &self,
        copy: &Copy,
        node: &RoutingNode,
        round: &RoutingAllocation<'_>,
    ) -> Answer {
        Ok(fits(copy, node, round))
    }

    fn can_remain(&self, copy: &Copy, node: &RoutingNode, round: &RoutingAllocation<'_>) -> Answer {
        Ok(fits(copy, node, round))
    }
}

fn fits(copy: &Copy, node: &RoutingNode, round: &RoutingAllocation<'_>) -> Decision {
    // Java reads `node.node()` without a check; a node gone from the
    // cluster is not a search node here.
    let search = node.node.as_ref().is_some_and(is_search_node);
    let (kind, word) = if search == copy.search_only() {
        (Kind::Yes, "compatible")
    } else {
        (Kind::No, "not compatible")
    };
    round.decision(kind, NAME, || {
        format!(
            "node and shard are {word}. node: [{}], is search node: [{search}], shard: [{}]",
            node.id,
            copy_summary(copy)
        )
    })
}
