//! `ShardsLimitAllocationDecider`: caps on the shards (and primaries) a
//! node holds, per index and across the cluster, within its pool.

use super::pool::{Pool, index_pool, node_pool};
use super::setting::int_at_least;
use super::{Answer, Decider};
use crate::allocation::RoutingAllocation;
use crate::copy::Copy;
use crate::decision::{Decision, Kind};
use crate::nodes::RoutingNode;

const NAME: &str = "shards_limit";
const INDEX_TOTAL: &str = "index.routing.allocation.total_shards_per_node";
const INDEX_PRIMARIES: &str = "index.routing.allocation.total_primary_shards_per_node";
const INDEX_REMOTE_TOTAL: &str = "index.routing.allocation.total_remote_capable_shards_per_node";
const INDEX_REMOTE_PRIMARIES: &str =
    "index.routing.allocation.total_remote_capable_primary_shards_per_node";
const CLUSTER_TOTAL: &str = "cluster.routing.allocation.total_shards_per_node";
const CLUSTER_PRIMARIES: &str = "cluster.routing.allocation.total_primary_shards_per_node";
const CLUSTER_REMOTE_TOTAL: &str =
    "cluster.routing.allocation.total_remote_capable_shards_per_node";

/// The decider.
pub struct ShardsLimit;

impl Decider for ShardsLimit {
    fn can_allocate_on(
        &self,
        copy: &Copy,
        node: &RoutingNode,
        round: &RoutingAllocation<'_>,
    ) -> Answer {
        decide(copy, node, round, |count, limit| count >= limit)
    }

    fn can_remain(&self, copy: &Copy, node: &RoutingNode, round: &RoutingAllocation<'_>) -> Answer {
        decide(copy, node, round, |count, limit| count > limit)
    }
}

fn decide(
    copy: &Copy,
    node: &RoutingNode,
    round: &RoutingAllocation<'_>,
    over: impl Fn(i64, i64) -> bool,
) -> Answer {
    let index = round.index(&copy.shard)?;
    let pool = index_pool(index);
    if pool != node_pool(node.node.as_ref()) {
        return Ok(Decision::Always);
    }
    let (index_settings, cluster) = (&index.settings, round.settings());
    let remote = pool == Pool::RemoteCapable;
    let (index_total_key, index_primaries_key, cluster_total_key) = if remote {
        (
            INDEX_REMOTE_TOTAL,
            INDEX_REMOTE_PRIMARIES,
            CLUSTER_REMOTE_TOTAL,
        )
    } else {
        (INDEX_TOTAL, INDEX_PRIMARIES, CLUSTER_TOTAL)
    };
    let index_total = i64::from(int_at_least(index_settings, index_total_key, -1, -1)?);
    let index_primaries = i64::from(int_at_least(index_settings, index_primaries_key, -1, -1)?);
    let cluster_total = i64::from(int_at_least(cluster, cluster_total_key, -1, -1)?);
    // No primary limit for remote-capable nodes.
    let cluster_primaries = if remote {
        -1
    } else {
        i64::from(int_at_least(cluster, CLUSTER_PRIMARIES, -1, -1)?)
    };
    if index_total <= 0 && index_primaries <= 0 && cluster_total <= 0 && cluster_primaries <= 0 {
        return Ok(round.decision(Kind::Yes, NAME, || {
            format!(
                "total shard limits are disabled: [index: {index_total}, index primary: {index_primaries}, cluster: {cluster_total}, cluster primary: {cluster_primaries}] <= 0"
            )
        }));
    }
    let count = |n: usize| i64::try_from(n).unwrap_or(i64::MAX);
    let (on_node, primaries_on_node) = round.routing_nodes().owning_counts(&node.id, None);
    let (on_node, primaries_on_node) = (count(on_node), count(primaries_on_node));
    if cluster_total > 0 && over(on_node, cluster_total) {
        return Ok(round.decision(Kind::No, NAME, || {
            format!("too many shards [{on_node}] allocated to this node, cluster setting [{cluster_total_key}={cluster_total}]")
        }));
    }
    if copy.primary() && cluster_primaries > 0 && over(primaries_on_node, cluster_primaries) {
        return Ok(round.decision(Kind::No, NAME, || {
            format!(
                "too many primary shards [{primaries_on_node}] allocated to this node, cluster setting [{CLUSTER_PRIMARIES}={cluster_primaries}]"
            )
        }));
    }
    let name = &copy.shard.index.name;
    let (of_index, primaries_of_index) = round.routing_nodes().owning_counts(&node.id, Some(name));
    let (of_index, primaries_of_index) = (count(of_index), count(primaries_of_index));
    if index_total > 0 && over(of_index, index_total) {
        return Ok(round.decision(Kind::No, NAME, || {
            format!(
                "too many shards [{of_index}] allocated to this node for index [{name}], index setting [{index_total_key}={index_total}]"
            )
        }));
    }
    if index_primaries > 0 && copy.primary() && over(primaries_of_index, index_primaries) {
        return Ok(round.decision(Kind::No, NAME, || {
            format!(
                "too many primary shards [{primaries_of_index}] allocated to this node for index [{name}], index setting [{index_primaries_key}={index_primaries}]"
            )
        }));
    }
    Ok(round.decision(Kind::Yes, NAME, || {
        format!(
            "the shard count [{on_node}] for this node is under the index limit [{index_total}], index primary limit [{index_primaries}], cluster level node limit [{cluster_total}] and cluster level primary node limit [{cluster_primaries}]"
        )
    }))
}
