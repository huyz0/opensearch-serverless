//! `ClusterRebalanceAllocationDecider`: rebalance only once every shard
//! (or every primary) is active, as `allow_rebalance` says.

use super::{Answer, Decider};
use crate::allocation::RoutingAllocation;
use crate::copy::Copy;
use crate::decision::Kind;
use crate::error::AllocationError;

const NAME: &str = "cluster_rebalance";
const ALLOW: &str = "cluster.routing.allocation.allow_rebalance";

/// The decider.
pub struct ClusterRebalance;

/// `ClusterRebalanceType.parseString`.
fn allow(round: &RoutingAllocation<'_>) -> Result<&'static str, AllocationError> {
    let Some(value) = round.settings().get(ALLOW) else {
        return Ok("indices_all_active");
    };
    let is = |a: &str| value.eq_ignore_ascii_case(a);
    if is("always") {
        Ok("always")
    } else if is("indices_primaries_active") || is("indicesPrimariesActive") {
        Ok("indices_primaries_active")
    } else if is("indices_all_active") || is("indicesAllActive") {
        Ok("indices_all_active")
    } else {
        Err(AllocationError::setting(
            ALLOW,
            format!("Illegal value for {ALLOW}: {value}"),
        ))
    }
}

impl Decider for ClusterRebalance {
    fn can_rebalance_copy(&self, _copy: &Copy, round: &RoutingAllocation<'_>) -> Answer {
        self.can_rebalance(round)
    }

    fn can_rebalance(&self, round: &RoutingAllocation<'_>) -> Answer {
        let kind = allow(round)?;
        let nodes = round.routing_nodes();
        let (inactive_primaries, inactive_shards, _) = nodes.counts();
        let no = |what: &str| {
            let what = what.to_owned();
            Ok(round.decision(Kind::No, NAME, move || {
                format!(
                    "the cluster has {what} shards and cluster setting [{ALLOW}] is set to [{kind}]"
                )
            }))
        };
        match kind {
            "indices_primaries_active" => {
                // `hasUnassignedPrimaries` counts the ignored ones too.
                if nodes
                    .unassigned()
                    .iter()
                    .chain(nodes.ignored())
                    .any(|c| c.primary())
                {
                    return no("unassigned primary");
                }
                if inactive_primaries > 0 {
                    return no("inactive primary");
                }
                return Ok(round.decision(Kind::Yes, NAME, || {
                    "all primary shards are active".to_owned()
                }));
            }
            "indices_all_active" => {
                if !nodes.unassigned().is_empty() || !nodes.ignored().is_empty() {
                    return no("unassigned");
                }
                if inactive_shards > 0 {
                    return no("inactive");
                }
            }
            _ => {}
        }
        Ok(round.decision(Kind::Yes, NAME, || "all shards are active".to_owned()))
    }
}
