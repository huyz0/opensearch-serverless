//! `FilterAllocationDecider`: cluster and index require, include and
//! exclude filters.
//!
//! Ported from `routing/allocation/decider/FilterAllocationDecider.java`
//! at 3.10.0. Cluster filters come first, then the index's; the first
//! that refuses the node answers. A shrunken index's first copies may go
//! only to nodes its initial-recovery filter names. The replica rule for
//! a migration to a remote store is not here: rounds refuse a migrating
//! cluster.

use oss_stock_cluster_state::metadata::index::IndexMetadata;
use oss_stock_cluster_state::routing::recovery::RecoverySource;
use oss_transport::node::DiscoveryNode;

use super::node_filters::{NodeFilters, Op};
use super::{Answer, Decider};
use crate::allocation::RoutingAllocation;
use crate::copy::Copy;
use crate::decision::{Decision, Kind};
use crate::nodes::RoutingNode;

const NAME: &str = "filter";
const CLUSTER: &str = "cluster.routing.allocation";
const INDEX: &str = "index.routing.allocation";

/// The filter decider.
pub struct Filter;

impl Decider for Filter {
    fn can_allocate_on(
        &self,
        copy: &Copy,
        node: &RoutingNode,
        round: &RoutingAllocation<'_>,
    ) -> Answer {
        let Some(found) = &node.node else {
            return Ok(Decision::Always);
        };
        if copy.unassigned()
            && matches!(
                copy.routing.recovery_source,
                Some(RecoverySource::LocalShards)
            )
        {
            let index = round.index(&copy.shard)?;
            let initial = NodeFilters::from_settings(
                &index.settings,
                "index.routing.allocation.initial_recovery.",
                Op::Or,
            );
            if let Some(initial) = initial.filter(|f| !f.matches(found)) {
                return Ok(round.decision(Kind::No, NAME, || {
                    format!(
                        "initial allocation of the shrunken index is only allowed on nodes [{initial}] that hold a copy of every shard in the index"
                    )
                }));
            }
        }
        should_filter(copy, found, round)
    }

    fn can_remain(&self, copy: &Copy, node: &RoutingNode, round: &RoutingAllocation<'_>) -> Answer {
        match &node.node {
            Some(found) => should_filter(copy, found, round),
            None => Ok(Decision::Always),
        }
    }

    fn can_allocate_index_on(
        &self,
        index: &IndexMetadata,
        node: &RoutingNode,
        round: &RoutingAllocation<'_>,
    ) -> Answer {
        Ok(node.node.as_ref().map_or(Decision::Always, |found| {
            index_filtered(index, found, round)
        }))
    }

    fn should_auto_expand_to_node(
        &self,
        index: &IndexMetadata,
        node: &DiscoveryNode,
        round: &RoutingAllocation<'_>,
    ) -> Answer {
        Ok(index_filtered(index, node, round))
    }

    fn can_allocate_any_shard_to_node(
        &self,
        node: &RoutingNode,
        round: &RoutingAllocation<'_>,
    ) -> Answer {
        let no = node
            .node
            .as_ref()
            .and_then(|found| cluster_filter(found, round));
        Ok(match no {
            Some(no) if no.is_bare_no() => no,
            _ => Decision::Always,
        })
    }
}

fn should_filter(copy: &Copy, node: &DiscoveryNode, round: &RoutingAllocation<'_>) -> Answer {
    if let Some(no) = cluster_filter(node, round) {
        return Ok(no);
    }
    Ok(index_filtered(round.index(&copy.shard)?, node, round))
}

/// `shouldFilter(indexMetadata, node, allocation)`.
fn index_filtered(
    index: &IndexMetadata,
    node: &DiscoveryNode,
    round: &RoutingAllocation<'_>,
) -> Decision {
    if let Some(no) = cluster_filter(node, round).or_else(|| index_filter(index, node, round)) {
        return no;
    }
    round.decision(Kind::Yes, NAME, || {
        "node passes include/exclude/require filters".to_owned()
    })
}

fn cluster_filter(node: &DiscoveryNode, round: &RoutingAllocation<'_>) -> Option<Decision> {
    let settings = round.settings();
    let group =
        |kind: &str, op| NodeFilters::from_settings(settings, &format!("{CLUSTER}.{kind}."), op);
    if let Some(f) = group("require", Op::And).filter(|f| !f.matches(node)) {
        return Some(round.decision(Kind::No, NAME, || {
            format!("node does not match cluster setting [{CLUSTER}.require] filters [{f}]")
        }));
    }
    if let Some(f) = group("include", Op::Or).filter(|f| !f.matches(node)) {
        // Java's wording, missing "match", kept.
        return Some(round.decision(Kind::No, NAME, || {
            format!("node does not cluster setting [{CLUSTER}.include] filters [{f}]")
        }));
    }
    if let Some(f) = group("exclude", Op::Or).filter(|f| f.matches(node)) {
        return Some(round.decision(Kind::No, NAME, || {
            format!("node matches cluster setting [{CLUSTER}.exclude] filters [{f}]")
        }));
    }
    None
}

fn index_filter(
    index: &IndexMetadata,
    node: &DiscoveryNode,
    round: &RoutingAllocation<'_>,
) -> Option<Decision> {
    let settings = &index.settings;
    let group =
        |kind: &str, op| NodeFilters::from_settings(settings, &format!("{INDEX}.{kind}."), op);
    if let Some(f) = group("require", Op::And).filter(|f| !f.matches(node)) {
        return Some(round.decision(Kind::No, NAME, || {
            format!("node does not match index setting [{INDEX}.require] filters [{f}]")
        }));
    }
    if let Some(f) = group("include", Op::Or).filter(|f| !f.matches(node)) {
        return Some(round.decision(Kind::No, NAME, || {
            format!("node does not match index setting [{INDEX}.include] filters [{f}]")
        }));
    }
    if let Some(f) = group("exclude", Op::Or).filter(|f| f.matches(node)) {
        // Java prints the group setting's key, with its trailing dot.
        return Some(round.decision(Kind::No, NAME, || {
            format!("node matches index setting [{INDEX}.exclude.] filters [{f}]")
        }));
    }
    None
}
