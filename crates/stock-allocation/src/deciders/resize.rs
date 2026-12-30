//! `ResizeAllocationDecider`: a split or cloned index's shard starts
//! where its source primary is active.

use oss_stock_cluster_state::metadata::index::IndexMetadata;
use oss_stock_cluster_state::routing::Index;
use oss_stock_cluster_state::routing::recovery::RecoverySource;

use super::{Answer, Decider};
use crate::allocation::RoutingAllocation;
use crate::copy::{Copy, ShardId};
use crate::decision::{Decision, Kind};
use crate::error::AllocationError;
use crate::nodes::RoutingNode;

const NAME: &str = "resize";
const SOURCE_NAME: &str = "index.resize.source.name";
const SOURCE_UUID: &str = "index.resize.source.uuid";
const SHARDS: &str = "index.number_of_shards";

/// The decider.
pub struct Resize;

impl Decider for Resize {
    fn can_allocate(&self, copy: &Copy, round: &RoutingAllocation<'_>) -> Answer {
        decide(copy, None, round)
    }

    fn can_allocate_on(
        &self,
        copy: &Copy,
        node: &RoutingNode,
        round: &RoutingAllocation<'_>,
    ) -> Answer {
        decide(copy, Some(node), round)
    }

    fn can_force_allocate_primary(
        &self,
        copy: &Copy,
        node: &RoutingNode,
        round: &RoutingAllocation<'_>,
    ) -> Answer {
        decide(copy, Some(node), round)
    }
}

pub(crate) fn shards(index: &IndexMetadata) -> i32 {
    index
        .settings
        .get(SHARDS)
        .and_then(|v| v.parse().ok())
        .unwrap_or(-1)
}

fn decide(copy: &Copy, node: Option<&RoutingNode>, round: &RoutingAllocation<'_>) -> Answer {
    if copy.unassigned_info().is_none()
        || !matches!(
            copy.routing.recovery_source,
            Some(RecoverySource::LocalShards)
        )
    {
        return Ok(Decision::Always);
    }
    let index = round.index(&copy.shard)?;
    let source_index = Index {
        name: index
            .settings
            .get(SOURCE_NAME)
            .unwrap_or_default()
            .to_owned(),
        uuid: index
            .settings
            .get(SOURCE_UUID)
            .unwrap_or_default()
            .to_owned(),
    };
    let source = round
        .state()
        .metadata
        .indices
        .get(&source_index.name)
        .filter(|m| m.settings.get("index.uuid") == Some(source_index.uuid.as_str()));
    let Some(source) = source else {
        return Ok(round.decision(Kind::No, NAME, || {
            format!(
                "resize source index [[{}/{}]] doesn't exists",
                source_index.name, source_index.uuid
            )
        }));
    };
    let (target_shards, source_shards) = (shards(index), shards(source));
    if target_shards < source_shards {
        return Ok(Decision::Always);
    }
    let id = if target_shards == source_shards {
        copy.shard.id
    } else {
        split_source(copy.shard.id, source, source_shards, target_shards)?
    };
    let source_shard = ShardId::new(&source_index, id);
    let Some(primary) = round.routing_nodes().active_primary(&source_shard) else {
        return Ok(round.decision(Kind::No, NAME, || {
            format!("source primary shard [{source_shard}] is not active")
        }));
    };
    Ok(match node {
        Some(node) if primary.node() == Some(node.id.as_str()) => {
            round.decision(Kind::Yes, NAME, || {
                "source primary is allocated on this node".to_owned()
            })
        }
        Some(_) => round.decision(Kind::No, NAME, || {
            "source primary is allocated on another node".to_owned()
        }),
        None => round.decision(Kind::Yes, NAME, || "source primary is active".to_owned()),
    })
}

/// `selectSplitShard`: the source shard a split target shard reads.
fn split_source(
    id: i32,
    source: &IndexMetadata,
    source_shards: i32,
    target_shards: i32,
) -> Result<i32, AllocationError> {
    let invalid = |message: String| AllocationError::setting(SHARDS, message);
    if id >= target_shards {
        return Err(invalid(format!(
            "the number of target shards ({target_shards}) must be greater than the shard id: {id}"
        )));
    }
    let factor = target_shards
        .checked_div(source_shards)
        .filter(|f| f.checked_mul(source_shards) == Some(target_shards))
        .ok_or_else(|| {
            invalid(format!(
                "the number of source shards [{source_shards}] must be a factor of [{target_shards}]"
            ))
        })?;
    let routing = if source_shards == 1 {
        target_shards
    } else {
        source.routing_num_shards
    };
    if routing.checked_rem(target_shards) != Some(0) {
        return Err(invalid(format!(
            "the number of routing shards [{routing}] must be a multiple of the target shards [{target_shards}]"
        )));
    }
    id.checked_div(factor).ok_or_else(|| {
        invalid(format!(
            "no split of [{source_shards}] into [{target_shards}]"
        ))
    })
}
