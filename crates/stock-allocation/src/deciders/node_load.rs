//! `NodeLoadAwareAllocationDecider`: no node takes more than its share
//! of the provisioned capacity, plus a skew, so losing nodes does not
//! overload the rest.

use super::setting::int_at_least;
use super::{Answer, Decider};
use crate::allocation::RoutingAllocation;
use crate::copy::Copy;
use crate::decision::Kind;
use crate::error::AllocationError;
use crate::metadata_update::NUMBER_OF_REPLICAS;
use crate::nodes::RoutingNode;

const NAME: &str = "load_awareness";
const CAPACITY: &str = "cluster.routing.allocation.load_awareness.provisioned_capacity";
const SKEW: &str = "cluster.routing.allocation.load_awareness.skew_factor";
const UNASSIGNED_PRIMARIES: &str =
    "cluster.routing.allocation.load_awareness.allow_unassigned_primaries";
const FLAT_SKEW: &str = "cluster.routing.allocation.load_awareness.flat_skew";

/// The decider.
pub struct NodeLoad;

impl Decider for NodeLoad {
    fn can_allocate_on(
        &self,
        copy: &Copy,
        node: &RoutingNode,
        round: &RoutingAllocation<'_>,
    ) -> Answer {
        under_capacity(copy, node, round, |count, limit| count >= limit)
    }

    fn can_remain(&self, copy: &Copy, node: &RoutingNode, round: &RoutingAllocation<'_>) -> Answer {
        under_capacity(copy, node, round, |count, limit| count > limit)
    }
}

/// `Setting.doubleSetting(key, 50, -1)`.
fn skew_factor(round: &RoutingAllocation<'_>) -> Result<f64, AllocationError> {
    let Some(value) = round.settings().get(SKEW) else {
        return Ok(50.0);
    };
    let parsed: f64 = value.parse().map_err(|_| {
        AllocationError::setting(
            SKEW,
            format!("Failed to parse value [{value}] for setting [{SKEW}]"),
        )
    })?;
    if parsed < -1.0 {
        return Err(AllocationError::setting(
            SKEW,
            format!("Failed to parse value [{value}] for setting [{SKEW}] must be >= -1.0"),
        ));
    }
    Ok(parsed)
}

/// `Metadata.getTotalNumberOfShards`: every index's shards times its copies.
fn total_shards(round: &RoutingAllocation<'_>) -> i64 {
    let int = |s: &oss_stock_cluster_state::wire::settings::Settings, k: &str| -> i64 {
        s.get(k).and_then(|v| v.parse().ok()).unwrap_or(0)
    };
    round
        .state()
        .metadata
        .indices
        .iter()
        .fold(0, |total: i64, (_, index)| {
            let s = &index.settings;
            let copies = int(s, NUMBER_OF_REPLICAS)
                .saturating_add(int(s, "index.number_of_search_replicas"))
                .saturating_add(1);
            total.saturating_add(int(s, "index.number_of_shards").saturating_mul(copies))
        })
}

fn under_capacity(
    copy: &Copy,
    node: &RoutingNode,
    round: &RoutingAllocation<'_>,
    over: impl Fn(i64, i64) -> bool,
) -> Answer {
    let capacity = int_at_least(round.settings(), CAPACITY, -1, -1)?;
    let skew = skew_factor(round)?;
    if capacity <= 0 || skew < 0.0 {
        return Ok(round.decision(Kind::Yes, NAME, || {
            format!(
                "overload awareness allocation is not enabled, set cluster setting [{SKEW}] and cluster setting [{CAPACITY}] to enable it"
            )
        }));
    }
    let allow_unassigned = match round.settings().get(UNASSIGNED_PRIMARIES) {
        None | Some("true") => true,
        Some("false") => false,
        Some(v) => {
            return Err(AllocationError::setting(
                UNASSIGNED_PRIMARIES,
                format!("Failed to parse value [{v}] as only [true] or [false] are allowed."),
            ));
        }
    };
    if copy.unassigned() && copy.primary() && allow_unassigned {
        return Ok(round.decision(Kind::Yes, NAME, || {
            format!(
                "overload allocation awareness is allowed for unassigned primaries, set cluster setting [{UNASSIGNED_PRIMARIES}] to disable it"
            )
        }));
    }
    let flat_skew = int_at_least(round.settings(), FLAT_SKEW, 2, 2)?;
    // Java divides as floats, then scales by the skew in doubles.
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        reason = "Java's float arithmetic"
    )]
    let average = total_shards(round) as f32 / capacity as f32;
    let scaled = (f64::from(average) * (1.0 + skew / 100.0)).ceil();
    #[allow(
        clippy::cast_possible_truncation,
        reason = "Java's (int) cast saturates as Rust's does"
    )]
    let limit = i64::from(flat_skew).saturating_add(scaled as i32 as i64);
    let count = round.routing_nodes().owning_counts(&node.id, None).0;
    let count = i64::try_from(count).unwrap_or(i64::MAX);
    if over(count, limit) {
        return Ok(round.decision(Kind::No, NAME, || {
            format!(
                "too many shards [{count}] allocated to this node, limit per node [{limit}] considering overload factor [{skew:.2}] and flat skew [{flat_skew}] based on capacity [{capacity}]"
            )
        }));
    }
    Ok(round.decision(Kind::Yes, NAME, || {
        "node meets all skew awareness attribute requirements".to_owned()
    }))
}
