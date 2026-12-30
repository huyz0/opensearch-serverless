//! `NodeVersionAllocationDecider`: copies recover only onto nodes as new
//! as their source.

use oss_stock_cluster_state::routing::recovery::RecoverySource;
use oss_transport::version::WireVersion;

use super::{Answer, Decider};
use crate::allocation::RoutingAllocation;
use crate::copy::Copy;
use crate::decision::{Decision, Kind};
use crate::error::AllocationError;
use crate::nodes::RoutingNode;

const NAME: &str = "node_version";
/// Read from the node's own settings, as Java's constructor does.
const REPLICATION_TYPE: &str = "index.replication.type";

/// The decider.
pub struct NodeVersion;

fn version_of(
    round: &RoutingAllocation<'_>,
    node: Option<&str>,
) -> Result<WireVersion, AllocationError> {
    node.and_then(|id| round.routing_nodes().node(id))
        .and_then(|n| n.node.as_ref())
        .map(|n| n.version)
        .ok_or_else(|| {
            AllocationError::inconsistent(format!(
                "no node [{}] for a copy",
                node.unwrap_or("null")
            ))
        })
}

impl Decider for NodeVersion {
    fn can_allocate_on(
        &self,
        copy: &Copy,
        node: &RoutingNode,
        round: &RoutingAllocation<'_>,
    ) -> Answer {
        let target = || version_of(round, Some(&node.id));
        if copy.primary() {
            if round.settings().get(REPLICATION_TYPE) == Some("SEGMENT") {
                for replica in round.routing_nodes().assigned_copies(&copy.shard) {
                    if replica.primary() || !replica.active() {
                        continue;
                    }
                    let (target, older) = (target()?, version_of(round, replica.node())?);
                    if target > older {
                        return Ok(round.decision(Kind::No, NAME, || {
                            format!(
                                "When segment replication is enabled, cannot relocate primary shard to a node with version [{target}] if it has a replica on older version [{older}]"
                            )
                        }));
                    }
                }
            }
            if copy.node().is_none() {
                if let Some(RecoverySource::Snapshot(snapshot)) = &copy.routing.recovery_source {
                    // The source carries the version as written, masked.
                    let taken = WireVersion::from_wire_id(snapshot.version.cast_unsigned());
                    let target = target()?;
                    return Ok(compare(round, target >= taken, || {
                        if target >= taken {
                            format!(
                                "node version [{target}] is the same or newer than snapshot version [{taken}]"
                            )
                        } else {
                            format!(
                                "node version [{target}] is older than the snapshot version [{taken}]"
                            )
                        }
                    }));
                }
                return Ok(round.decision(Kind::Yes, NAME, || {
                    "the primary shard is new or already existed on the node".to_owned()
                }));
            }
            let (target, source) = (target()?, version_of(round, copy.node())?);
            return Ok(compare(round, target >= source, || {
                if target >= source {
                    format!(
                        "can relocate primary shard from a node with version [{source}] to a node with equal-or-newer version [{target}]"
                    )
                } else {
                    format!(
                        "cannot relocate primary shard from a node with version [{source}] to a node with older version [{target}]"
                    )
                }
            }));
        }
        let Some(primary) = round.routing_nodes().active_primary(&copy.shard) else {
            return Ok(round.decision(Kind::Yes, NAME, || "no active primary shard yet".to_owned()));
        };
        let (target, source) = (target()?, version_of(round, primary.node())?);
        Ok(compare(round, target >= source, || {
            if target >= source {
                format!(
                    "can allocate replica shard to a node with version [{target}] since this is equal-or-newer than the primary version [{source}]"
                )
            } else {
                format!(
                    "cannot allocate replica shard to a node with version [{target}] since this is older than the primary version [{source}]"
                )
            }
        }))
    }
}

fn compare(round: &RoutingAllocation<'_>, yes: bool, explain: impl FnOnce() -> String) -> Decision {
    round.decision(if yes { Kind::Yes } else { Kind::No }, NAME, explain)
}
