//! `SameShardAllocationDecider`: one copy of a shard per node, and with
//! `cluster.routing.allocation.same_shard.host`, per host.
//!
//! Ported from `routing/allocation/decider/SameShardAllocationDecider.java`
//! at 3.10.0. Hosts compare by address when both nodes have one, else by
//! name.

use oss_transport::node::DiscoveryNode;

use super::{Answer, Decider};
use crate::AllocationError;
use crate::allocation::RoutingAllocation;
use crate::copy::Copy;
use crate::decision::{Decision, Kind};
use crate::nodes::RoutingNode;
use crate::summary::copy_summary;

const NAME: &str = "same_shard";
const SAME_HOST: &str = "cluster.routing.allocation.same_shard.host";

/// The same-shard decider.
pub struct SameShard;

impl Decider for SameShard {
    fn can_force_allocate_primary(
        &self,
        copy: &Copy,
        node: &RoutingNode,
        round: &RoutingAllocation<'_>,
    ) -> Answer {
        Ok(same_node(copy, node, round).unwrap_or_else(|| {
            round.decision(Kind::Yes, NAME, || {
                "this node does not hold a copy of this shard".to_owned()
            })
        }))
    }

    fn can_allocate_on(
        &self,
        copy: &Copy,
        node: &RoutingNode,
        round: &RoutingAllocation<'_>,
    ) -> Answer {
        if let Some(no) = same_node(copy, node, round) {
            return Ok(no);
        }
        let assigned = round.routing_nodes().assigned_copies(&copy.shard);
        let same_host = match round.settings().get(SAME_HOST) {
            None | Some("false") => false,
            Some("true") => true,
            Some(v) => {
                return Err(AllocationError::Setting {
                    key: SAME_HOST.to_owned(),
                    message: format!(
                        "Failed to parse value [{v}] as only [true] or [false] are allowed."
                    ),
                });
            }
        };
        if !same_host {
            return Ok(round.decision(Kind::Yes, NAME, || {
                "this node does not hold a copy of this shard".to_owned()
            }));
        }
        if let Some(target) = &node.node {
            for id in round.routing_nodes().node_ids_in_java_order() {
                let Some(check) = round
                    .routing_nodes()
                    .node(&id)
                    .and_then(|n| n.node.as_ref())
                else {
                    continue;
                };
                let Some((by_address, host)) = same_host_as(check, target) else {
                    continue;
                };
                if assigned.iter().any(|c| c.node() == Some(id.as_str())) {
                    let kind = if by_address { "address" } else { "name" };
                    return Ok(round.decision(Kind::No, NAME, || {
                        format!(
                            "a copy of this shard is already allocated to host {kind} [{host}], on node [{}], and [{SAME_HOST}] is [true] which forbids more than one node on this host from holding a copy of this shard",
                            node.id
                        )
                    }));
                }
            }
        }
        Ok(round.decision(Kind::Yes, NAME, || {
            "none of the nodes on this host hold a copy of this shard".to_owned()
        }))
    }
}

/// Whether `check` shares `target`'s host: by address when both have one,
/// else by name; with the target's host as printed.
fn same_host_as<'t>(check: &DiscoveryNode, target: &'t DiscoveryNode) -> Option<(bool, &'t str)> {
    if !check.host_address.is_empty() && !target.host_address.is_empty() {
        return (check.host_address == target.host_address)
            .then_some((true, target.host_address.as_str()));
    }
    if !check.host_name.is_empty() && !target.host_name.is_empty() {
        return (check.host_name == target.host_name).then_some((false, target.host_name.as_str()));
    }
    None
}

/// `decideSameNode`'s no: the node already holds a copy of the shard.
fn same_node(copy: &Copy, node: &RoutingNode, round: &RoutingAllocation<'_>) -> Option<Decision> {
    let assigned = round.routing_nodes().assigned_copies(&copy.shard);
    for other in &assigned {
        if other.node() == Some(node.id.as_str()) {
            return Some(if other.same_allocation(copy) {
                round.decision(Kind::No, NAME, || {
                    format!(
                        "this shard is already allocated to this node [{}]",
                        copy_summary(copy)
                    )
                })
            } else {
                round.decision(Kind::No, NAME, || {
                    format!(
                        "a copy of this shard is already allocated to this node [{}]",
                        copy_summary(other)
                    )
                })
            });
        }
    }
    None
}
