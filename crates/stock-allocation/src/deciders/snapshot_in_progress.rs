//! `SnapshotInProgressAllocationDecider`: a primary being snapshotted
//! stays where it is until the shard's snapshot completes.

use oss_stock_cluster_state::customs::snapshots::Snapshots;
use oss_stock_cluster_state::customs::value::downcast;

use super::{Answer, Decider};
use crate::allocation::RoutingAllocation;
use crate::copy::Copy;
use crate::decision::Kind;
use crate::error::AllocationError;
use crate::nodes::RoutingNode;

const NAME: &str = "snapshot_in_progress";
/// `ShardState.completed()`: success, failed and missing.
const COMPLETED: [u8; 3] = [2, 3, 5];

/// The decider.
pub struct SnapshotInProgress;

impl Decider for SnapshotInProgress {
    fn can_rebalance_copy(&self, copy: &Copy, round: &RoutingAllocation<'_>) -> Answer {
        can_move(copy, round)
    }

    fn can_allocate_on(
        &self,
        copy: &Copy,
        _node: &RoutingNode,
        round: &RoutingAllocation<'_>,
    ) -> Answer {
        can_move(copy, round)
    }
}

fn can_move(copy: &Copy, round: &RoutingAllocation<'_>) -> Answer {
    if copy.primary() {
        let snapshots = match round.state().customs.get("snapshots") {
            Some(custom) => Some(
                downcast::<Snapshots>(custom.as_ref())
                    .map_err(|e| AllocationError::inconsistent(e.to_string()))?,
            ),
            None => None,
        };
        let entries = snapshots.map(|s| s.entries.as_slice()).unwrap_or_default();
        if entries.is_empty() {
            return Ok(round.decision(Kind::Yes, NAME, || {
                "no snapshots are currently running".to_owned()
            }));
        }
        let wire_shard = oss_stock_cluster_state::customs::common::ShardId {
            index: oss_stock_cluster_state::customs::common::Index {
                name: copy.shard.index.name.clone(),
                uuid: copy.shard.index.uuid.clone(),
            },
            id: copy.shard.id,
        };
        for entry in entries {
            let Some(status) = entry.shards.get(&wire_shard) else {
                continue;
            };
            if !COMPLETED.contains(&status.state)
                && status.node_id.is_some()
                && status.node_id.as_deref() == copy.node()
            {
                let on = status.node_id.clone().unwrap_or_default();
                return Ok(round.decision(Kind::Throttle, NAME, || {
                    format!(
                        "waiting for snapshotting of shard [{}] to complete on this node [{on}]",
                        copy.shard
                    )
                }));
            }
        }
    }
    Ok(round.decision(Kind::Yes, NAME, || {
        "the shard is not being snapshotted".to_owned()
    }))
}
