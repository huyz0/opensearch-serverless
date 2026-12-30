//! `ThrottlingAllocationDecider`: caps on recoveries into and out of each
//! node, with separate caps for a new index's first copies.

use super::setting::int_at_least;
use super::{Answer, Decider};
use crate::allocation::RoutingAllocation;
use crate::copy::Copy;
use crate::decision::{Decision, Kind};
use crate::error::AllocationError;
use crate::nodes::RoutingNode;
use crate::unassigned::reason;

const NAME: &str = "throttling";
const CONCURRENT: &str = "cluster.routing.allocation.node_concurrent_recoveries";
const INITIAL_PRIMARIES: &str = "cluster.routing.allocation.node_initial_primaries_recoveries";
const INITIAL_REPLICAS: &str = "cluster.routing.allocation.node_initial_replicas_recoveries";
const INCOMING: &str = "cluster.routing.allocation.node_concurrent_incoming_recoveries";
const OUTGOING: &str = "cluster.routing.allocation.node_concurrent_outgoing_recoveries";
/// `REMOTE_SEGMENT_REPOSITORY_NAME_ATTRIBUTE_KEYS`.
const REMOTE_SEGMENT_KEYS: [&str; 2] = [
    "remote_store.segment.repository",
    "remote_publication.segment.repository",
];

/// The decider.
pub struct Throttling;

/// The four limits, as the decider reads them from the round's settings.
struct Limits {
    initial_primaries: i64,
    initial_replicas: i64,
    incoming: i64,
    outgoing: i64,
}

fn limits(round: &RoutingAllocation<'_>) -> Result<Limits, AllocationError> {
    let settings = round.settings();
    let concurrent = int_at_least(settings, CONCURRENT, 2, 0)?;
    Ok(Limits {
        initial_primaries: int_at_least(settings, INITIAL_PRIMARIES, 4, 0)?.into(),
        initial_replicas: int_at_least(settings, INITIAL_REPLICAS, 4, 0)?.into(),
        incoming: int_at_least(settings, INCOMING, concurrent, 0)?.into(),
        outgoing: int_at_least(settings, OUTGOING, concurrent, 0)?.into(),
    })
}

fn remote_segment_node(node: Option<&oss_transport::node::DiscoveryNode>) -> bool {
    node.is_some_and(|n| {
        n.attributes
            .iter()
            .any(|(k, _)| REMOTE_SEGMENT_KEYS.contains(&k.as_str()))
    })
}

impl Decider for Throttling {
    fn can_allocate_on(
        &self,
        copy: &Copy,
        node: &RoutingNode,
        round: &RoutingAllocation<'_>,
    ) -> Answer {
        let limits = limits(round)?;
        let recoveries = round.routing_nodes().recoveries();
        if copy.primary() && copy.unassigned() {
            let current = recoveries.initial_primaries_incoming(&node.id);
            let limit = limits.initial_primaries;
            if current >= limit {
                return Ok(round.decision(Kind::Throttle, NAME, || {
                    format!(
                        "reached the limit of ongoing initial primary recoveries [{current}], cluster setting [{INITIAL_PRIMARIES}={limit}]"
                    )
                }));
            }
            return Ok(round.decision(Kind::Yes, NAME, || {
                format!("below primary recovery limit of [{limit}]")
            }));
        }
        let initial = copy
            .unassigned_info()
            .is_some_and(|i| i.reason == reason::INDEX_CREATED);
        let (current, in_limit, out_limit) = if initial {
            (
                recoveries.initial_incoming(&node.id),
                limits.initial_replicas,
                limits.initial_replicas,
            )
        } else {
            (
                recoveries.incoming(&node.id),
                limits.incoming,
                limits.outgoing,
            )
        };
        if current >= in_limit {
            return Ok(round.decision(Kind::Throttle, NAME, || {
                if initial {
                    format!(
                        "reached the limit of incoming shard recoveries [{current}], cluster setting [{INITIAL_REPLICAS}={in_limit}]"
                    )
                } else {
                    format!(
                        "reached the limit of incoming shard recoveries [{current}], cluster setting [{INCOMING}={in_limit}] (can also be set via [{CONCURRENT}])"
                    )
                }
            }));
        }
        if copy.search_only() && remote_segment_node(node.node.as_ref()) {
            return Ok(round.decision(Kind::Yes, NAME, || {
                format!("Remote based search replica below incoming recovery limit: [{current} < {in_limit}]")
            }));
        }
        let Some(primary) = round.routing_nodes().active_primary(&copy.shard) else {
            return Ok(round.decision(Kind::No, NAME, || {
                "primary shard for this replica is not yet active".to_owned()
            }));
        };
        let holder = primary.node().unwrap_or_default();
        let out = if initial {
            recoveries.initial_outgoing(holder)
        } else {
            recoveries.outgoing(holder)
        };
        if out >= out_limit {
            return Ok(round.decision(Kind::Throttle, NAME, || {
                if initial {
                    // Java prints the incoming limit here; both are the initial-replicas cap.
                    format!(
                        "reached the limit of outgoing shard recoveries [{out}] on the node [{holder}] which holds the primary, cluster setting [{INITIAL_REPLICAS}={in_limit}]"
                    )
                } else {
                    format!(
                        "reached the limit of outgoing shard recoveries [{out}] on the node [{holder}] which holds the primary, cluster setting [{OUTGOING}={out_limit}] (can also be set via [{CONCURRENT}])"
                    )
                }
            }));
        }
        Ok(round.decision(Kind::Yes, NAME, || {
            format!(
                "below shard recovery limit of outgoing: [{out} < {out_limit}] incoming: [{current} < {in_limit}]"
            )
        }))
    }

    fn can_move_away(&self, copy: &Copy, round: &RoutingAllocation<'_>) -> Answer {
        let limit = limits(round)?.outgoing;
        let nodes = round.routing_nodes();
        let out = if copy.primary() {
            nodes.recoveries().outgoing(copy.node().unwrap_or_default())
        } else if let Some(primary) = nodes.active_primary(&copy.shard) {
            nodes
                .recoveries()
                .outgoing(primary.node().unwrap_or_default())
        } else {
            let here = copy.node().and_then(|id| round.state().nodes.nodes.get(id));
            if !remote_segment_node(here) {
                return Ok(round.decision(Kind::No, NAME, || {
                    "primary shard for this replica is not yet active".to_owned()
                }));
            }
            0
        };
        Ok(outgoing_answer(round, out, limit))
    }

    fn can_allocate_any_shard_to_node(
        &self,
        node: &RoutingNode,
        round: &RoutingAllocation<'_>,
    ) -> Answer {
        let limit = limits(round)?.incoming;
        let incoming = round.routing_nodes().recoveries().incoming(&node.id);
        if incoming >= limit {
            return Ok(round.decision(Kind::Throttle, NAME, || {
                format!(
                    "too many incoming shards are currently recovering [{incoming}], limit: [{limit}] cluster setting [{INCOMING}={limit}]"
                )
            }));
        }
        Ok(round.decision(Kind::Yes, NAME, || {
            format!("below shard recovery limit of incoming: [{incoming} < {limit}]")
        }))
    }
}

fn outgoing_answer(round: &RoutingAllocation<'_>, out: i64, limit: i64) -> Decision {
    if out >= limit {
        return round.decision(Kind::Throttle, NAME, || {
            format!(
                "too many outgoing shards are currently recovering [{out}], limit: [{limit}] cluster setting [{OUTGOING}={limit}]"
            )
        });
    }
    round.decision(Kind::Yes, NAME, || {
        format!("below shard recovery limit of outgoing: [{out} < {limit}]")
    })
}
