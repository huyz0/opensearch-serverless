//! `TargetPoolAllocationDecider`: remote-capable shards only on warm
//! nodes, local shards on warm nodes only when those also hold the data
//! role.

use oss_stock_cluster_state::metadata::index::IndexMetadata;
use oss_transport::node::DiscoveryNode;

use super::pool::{Pool, has_role, index_pool, node_pool};
use super::{Answer, Decider};
use crate::allocation::RoutingAllocation;
use crate::copy::Copy;
use crate::decision::{Decision, Kind};
use crate::nodes::RoutingNode;
use crate::summary::copy_summary;

const NAME: &str = "target_pool";

/// The decider.
pub struct TargetPool;

fn has_data(node: Option<&DiscoveryNode>) -> bool {
    node.is_some_and(|n| has_role(n, "data"))
}

/// The answer for a shard or index pool against a node's, `what` naming
/// which ("Shard" or "Index").
fn fits(
    round: &RoutingAllocation<'_>,
    what: &str,
    pool: Pool,
    node: Option<&DiscoveryNode>,
) -> Decision {
    let target = node_pool(node);
    if pool == Pool::RemoteCapable && target == Pool::LocalOnly {
        return round.decision(Kind::No, NAME, || {
            format!("Routing pools are incompatible. {what} pool: [{pool}], node pool: [{target}]")
        });
    }
    if pool == Pool::LocalOnly && target == Pool::RemoteCapable && !has_data(node) {
        return round.decision(Kind::No, NAME, || {
            format!("Routing pools are incompatible. {what} pool: [{pool}], node pool: [{target}] without [data] role")
        });
    }
    round.decision(Kind::Yes, NAME, || {
        format!("Routing pools are compatible. {what} pool: [{pool}], node pool: [{target}]")
    })
}

impl Decider for TargetPool {
    fn can_allocate_on(
        &self,
        copy: &Copy,
        node: &RoutingNode,
        round: &RoutingAllocation<'_>,
    ) -> Answer {
        let pool = index_pool(round.index(&copy.shard)?);
        Ok(fits(round, "Shard", pool, node.node.as_ref()))
    }

    fn can_allocate_index_on(
        &self,
        index: &IndexMetadata,
        node: &RoutingNode,
        round: &RoutingAllocation<'_>,
    ) -> Answer {
        Ok(fits(round, "Index", index_pool(index), node.node.as_ref()))
    }

    fn should_auto_expand_to_node(
        &self,
        index: &IndexMetadata,
        node: &DiscoveryNode,
        round: &RoutingAllocation<'_>,
    ) -> Answer {
        Ok(fits(round, "Index", index_pool(index), Some(node)))
    }

    fn can_force_allocate_primary(
        &self,
        copy: &Copy,
        node: &RoutingNode,
        round: &RoutingAllocation<'_>,
    ) -> Answer {
        self.can_allocate_on(copy, node, round)
    }

    fn can_remain(&self, copy: &Copy, node: &RoutingNode, round: &RoutingAllocation<'_>) -> Answer {
        let target = index_pool(round.index(&copy.shard)?);
        let here = copy
            .node()
            .and_then(|id| round.routing_nodes().node(id))
            .and_then(|n| n.node.as_ref());
        let current = node_pool(here);
        if target == Pool::RemoteCapable && target != current {
            return Ok(round.decision(Kind::No, NAME, || {
                format!(
                    "Shard {} is allocated on a different pool {current} than the target pool {target}",
                    copy_summary(copy)
                )
            }));
        }
        if target == Pool::LocalOnly && target != current && !has_data(node.node.as_ref()) {
            return Ok(round.decision(Kind::No, NAME, || {
                format!("Routing pools are incompatible. Shard pool: [{target}], node pool: [{current}] without [data] role")
            }));
        }
        Ok(round.decision(Kind::Yes, NAME, || {
            format!("Routing pools are compatible. Shard pool: [{current}], node pool: [{target}]")
        }))
    }
}
