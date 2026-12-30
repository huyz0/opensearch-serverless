//! `ConcurrentRecoveriesAllocationDecider`: a cap on relocations across
//! the cluster, off (-1) by default.

use super::setting::int_at_least;
use super::{Answer, Decider};
use crate::allocation::RoutingAllocation;
use crate::copy::Copy;
use crate::decision::Kind;
use crate::nodes::RoutingNode;

const NAME: &str = "cluster_concurrent_recoveries";
const LIMIT: &str = "cluster.routing.allocation.cluster_concurrent_recoveries";

/// The decider.
pub struct ConcurrentRecoveries;

impl Decider for ConcurrentRecoveries {
    fn can_move_any_shard(&self, round: &RoutingAllocation<'_>) -> Answer {
        let limit = int_at_least(round.settings(), LIMIT, -1, -1)?;
        if limit == -1 {
            return Ok(round.decision(Kind::Yes, NAME, || {
                "undefined cluster concurrent recoveries".to_owned()
            }));
        }
        let relocating = round.routing_nodes().counts().2;
        if i64::try_from(relocating).unwrap_or(i64::MAX) >= i64::from(limit) {
            return Ok(round.decision(Kind::Throttle, NAME, || {
                format!(
                    "too many shards are concurrently relocating [{relocating}], limit: [{limit}] cluster setting [{LIMIT}={limit}]"
                )
            }));
        }
        Ok(round.decision(Kind::Yes, NAME, || {
            format!(
                "below threshold [{limit}] for concurrent recoveries, current relocating shard count [{relocating}]"
            )
        }))
    }

    fn can_allocate_on(
        &self,
        _copy: &Copy,
        _node: &RoutingNode,
        round: &RoutingAllocation<'_>,
    ) -> Answer {
        self.can_move_any_shard(round)
    }
}
