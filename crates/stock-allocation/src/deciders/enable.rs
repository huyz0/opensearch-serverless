//! `EnableAllocationDecider`: the `routing.allocation.enable` and
//! `routing.rebalance.enable` switches, per index over the cluster's.

use oss_stock_cluster_state::routing::recovery::RecoverySource;
use oss_stock_cluster_state::wire::settings::Settings;

use super::setting::upper;
use super::{Answer, Decider};
use crate::allocation::RoutingAllocation;
use crate::copy::Copy;
use crate::decision::Kind;
use crate::nodes::RoutingNode;

const NAME: &str = "enable";
const CLUSTER_ALLOCATION: &str = "cluster.routing.allocation.enable";
const INDEX_ALLOCATION: &str = "index.routing.allocation.enable";
const CLUSTER_REBALANCE: &str = "cluster.routing.rebalance.enable";
const INDEX_REBALANCE: &str = "index.routing.rebalance.enable";
const ALLOCATIONS: [&str; 4] = ["NONE", "NEW_PRIMARIES", "PRIMARIES", "ALL"];
const REBALANCES: [&str; 4] = ["NONE", "PRIMARIES", "REPLICAS", "ALL"];

/// The decider.
pub struct Enable;

/// The value in force, the index's when it sets one, and the text naming
/// where it came from.
fn in_force(
    round: &RoutingAllocation<'_>,
    index: &Settings,
    (index_key, cluster_key): (&str, &str),
    allowed: &[&'static str],
    illegal: &str,
) -> Result<(&'static str, String), crate::error::AllocationError> {
    let (value, scope, key) = if index.get(index_key).is_some() {
        (
            upper(index, index_key, "ALL", allowed, illegal)?,
            "index",
            index_key,
        )
    } else {
        (
            upper(round.settings(), cluster_key, "ALL", allowed, illegal)?,
            "cluster",
            cluster_key,
        )
    };
    let value = value.unwrap_or("ALL");
    Ok((
        value,
        format!("{scope} setting [{key}={}]", value.to_lowercase()),
    ))
}

impl Decider for Enable {
    fn can_allocate_on(
        &self,
        copy: &Copy,
        _node: &RoutingNode,
        round: &RoutingAllocation<'_>,
    ) -> Answer {
        self.can_allocate(copy, round)
    }

    fn can_allocate(&self, copy: &Copy, round: &RoutingAllocation<'_>) -> Answer {
        if round.ignore_disable() {
            return Ok(round.decision(Kind::Yes, NAME, || {
                "explicitly ignoring any disabling of allocation due to manual allocation commands via the reroute API".to_owned()
            }));
        }
        let index = &round.index(&copy.shard)?.settings;
        let (enable, from) = in_force(
            round,
            index,
            (INDEX_ALLOCATION, CLUSTER_ALLOCATION),
            &ALLOCATIONS,
            "allocation.enable",
        )?;
        let (kind, text) = match enable {
            "NONE" => (
                Kind::No,
                format!("no allocations are allowed due to {from}"),
            ),
            "NEW_PRIMARIES" => {
                let existing = matches!(
                    copy.routing.recovery_source,
                    Some(RecoverySource::ExistingStore { .. })
                );
                if copy.primary() && !copy.active() && !existing {
                    (Kind::Yes, "new primary allocations are allowed".to_owned())
                } else {
                    (
                        Kind::No,
                        format!("non-new primary allocations are forbidden due to {from}"),
                    )
                }
            }
            "PRIMARIES" if copy.primary() => {
                (Kind::Yes, "primary allocations are allowed".to_owned())
            }
            "PRIMARIES" => (
                Kind::No,
                format!("replica allocations are forbidden due to {from}"),
            ),
            _ => (Kind::Yes, "all allocations are allowed".to_owned()),
        };
        Ok(round.decision(kind, NAME, || text))
    }

    fn can_rebalance(&self, round: &RoutingAllocation<'_>) -> Answer {
        if round.ignore_disable() {
            return Ok(round.decision(Kind::Yes, NAME, || {
                "allocation is explicitly ignoring any disabling of rebalancing".to_owned()
            }));
        }
        let cluster = upper(
            round.settings(),
            CLUSTER_REBALANCE,
            "ALL",
            &REBALANCES,
            "rebalance.enable",
        )?;
        if cluster == Some("NONE") {
            for (_, index) in round.state().metadata.indices.iter() {
                if index.settings.get(INDEX_REBALANCE).is_some()
                    && upper(
                        &index.settings,
                        INDEX_REBALANCE,
                        "ALL",
                        &REBALANCES,
                        "rebalance.enable",
                    )? != Some("NONE")
                {
                    return Ok(round.decision(Kind::Yes, NAME, || {
                        "rebalancing is permitted on one or more indices".to_owned()
                    }));
                }
            }
            return Ok(round.decision(Kind::No, NAME, || {
                format!(
                    "no rebalancing is allowed due to cluster setting [{CLUSTER_REBALANCE}=none]"
                )
            }));
        }
        Ok(round.decision(Kind::Yes, NAME, || {
            "rebalancing is not globally disabled".to_owned()
        }))
    }

    fn can_rebalance_copy(&self, copy: &Copy, round: &RoutingAllocation<'_>) -> Answer {
        if round.ignore_disable() {
            return Ok(round.decision(Kind::Yes, NAME, || {
                "allocation is explicitly ignoring any disabling of rebalancing".to_owned()
            }));
        }
        let index = &round.index(&copy.shard)?.settings;
        let (enable, from) = in_force(
            round,
            index,
            (INDEX_REBALANCE, CLUSTER_REBALANCE),
            &REBALANCES,
            "rebalance.enable",
        )?;
        let (kind, text) = match enable {
            "NONE" => (Kind::No, format!("no rebalancing is allowed due to {from}")),
            "PRIMARIES" if copy.primary() => {
                (Kind::Yes, "primary rebalancing is allowed".to_owned())
            }
            "PRIMARIES" => (
                Kind::No,
                format!("replica rebalancing is forbidden due to {from}"),
            ),
            "REPLICAS" if !copy.primary() => {
                (Kind::Yes, "replica rebalancing is allowed".to_owned())
            }
            "REPLICAS" => (
                Kind::No,
                format!("primary rebalancing is forbidden due to {from}"),
            ),
            _ => (Kind::Yes, "all rebalancing is allowed".to_owned()),
        };
        Ok(round.decision(kind, NAME, || text))
    }
}
