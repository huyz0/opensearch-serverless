//! `RebalanceOnlyWhenActiveAllocationDecider`: a shard moves for balance
//! only once all its copies are active.

use super::{Answer, Decider};
use crate::allocation::RoutingAllocation;
use crate::copy::Copy;
use crate::decision::Kind;
use crate::metadata_update::NUMBER_OF_REPLICAS;

const NAME: &str = "rebalance_only_when_active";

/// The decider.
pub struct RebalanceOnlyWhenActive;

impl Decider for RebalanceOnlyWhenActive {
    fn can_rebalance_copy(&self, copy: &Copy, round: &RoutingAllocation<'_>) -> Answer {
        let replicas = round
            .index(&copy.shard)?
            .settings
            .get(NUMBER_OF_REPLICAS)
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        if !round
            .routing_nodes()
            .all_replicas_active(&copy.shard, replicas)
        {
            return Ok(round.decision(Kind::No, NAME, || {
                "rebalancing is not allowed until all replicas in the cluster are active".to_owned()
            }));
        }
        Ok(round.decision(Kind::Yes, NAME, || {
            "rebalancing is allowed as all replicas are active in the cluster".to_owned()
        }))
    }
}
