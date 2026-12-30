//! `ConcurrentRebalanceAllocationDecider`: a cap on relocations started
//! for balance, two by default.

use super::setting::int_at_least;
use super::{Answer, Decider};
use crate::allocation::RoutingAllocation;
use crate::copy::Copy;
use crate::decision::Kind;

const NAME: &str = "concurrent_rebalance";
const LIMIT: &str = "cluster.routing.allocation.cluster_concurrent_rebalance";

/// The decider.
pub struct ConcurrentRebalance;

impl Decider for ConcurrentRebalance {
    fn can_rebalance_copy(&self, _copy: &Copy, round: &RoutingAllocation<'_>) -> Answer {
        self.can_rebalance(round)
    }

    fn can_rebalance(&self, round: &RoutingAllocation<'_>) -> Answer {
        let limit = int_at_least(round.settings(), LIMIT, 2, -1)?;
        if limit == -1 {
            return Ok(round.decision(Kind::Yes, NAME, || {
                "unlimited concurrent rebalances are allowed".to_owned()
            }));
        }
        let relocating = round.routing_nodes().counts().2;
        if i64::try_from(relocating).unwrap_or(i64::MAX) >= i64::from(limit) {
            return Ok(round.decision(Kind::Throttle, NAME, || {
                format!(
                    "reached the limit of concurrently rebalancing shards [{relocating}], cluster setting [{LIMIT}={limit}]"
                )
            }));
        }
        Ok(round.decision(Kind::Yes, NAME, || {
            format!(
                "below threshold [{limit}] for concurrent rebalances, current rebalance shard count [{relocating}]"
            )
        }))
    }
}
