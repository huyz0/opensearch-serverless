//! `RestoreInProgressAllocationDecider`: a copy restoring from a snapshot
//! starts only while its restore is running.
//!

use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::customs::in_progress::Restores;
use oss_stock_cluster_state::customs::value::downcast;
use oss_stock_cluster_state::routing::recovery::RecoverySource;

use super::{Answer, Decider};
use crate::allocation::RoutingAllocation;
use crate::copy::Copy;
use crate::decision::Kind;
use crate::error::AllocationError;
use crate::nodes::RoutingNode;

const NAME: &str = "restore_in_progress";
const NO_API_RESTORE: &str = "_no_api_";
/// `RestoreInProgress.State`: success and failure are completed.
const COMPLETED: [u8; 2] = [2, 3];

/// The state's restores in progress, when it carries the custom (Java
/// keeps it, empty, once restores end).
pub(crate) fn restores(state: &ClusterState) -> Result<Option<&Restores>, AllocationError> {
    state
        .customs
        .get("restore")
        .map(|custom| {
            downcast::<Restores>(custom.as_ref())
                .map_err(|e| AllocationError::inconsistent(e.to_string()))
        })
        .transpose()
}

/// The decider.
pub struct RestoreInProgress;

impl Decider for RestoreInProgress {
    fn can_allocate_on(
        &self,
        copy: &Copy,
        _node: &RoutingNode,
        round: &RoutingAllocation<'_>,
    ) -> Answer {
        self.can_allocate(copy, round)
    }

    fn can_allocate(&self, copy: &Copy, round: &RoutingAllocation<'_>) -> Answer {
        let Some(RecoverySource::Snapshot(source)) = &copy.routing.recovery_source else {
            return Ok(round.decision(Kind::Yes, NAME, || {
                "ignored as shard is not being recovered from a snapshot".to_owned()
            }));
        };
        if source.restore_uuid == NO_API_RESTORE {
            return Ok(round.decision(Kind::Yes, NAME, || "not an API-level restore".to_owned()));
        }
        let restoring = restores(round.state())?
            .and_then(|r| r.entries.get(&source.restore_uuid))
            .and_then(|entry| {
                entry
                    .shards
                    .get(&oss_stock_cluster_state::customs::common::ShardId {
                        index: oss_stock_cluster_state::customs::common::Index {
                            name: copy.shard.index.name.clone(),
                            uuid: copy.shard.index.uuid.clone(),
                        },
                        id: copy.shard.id,
                    })
            })
            .is_some_and(|status| !COMPLETED.contains(&status.state));
        if restoring {
            return Ok(round.decision(Kind::Yes, NAME, || {
                "shard is currently being restored".to_owned()
            }));
        }
        Ok(round.decision(Kind::No, NAME, || {
            let details = copy.unassigned_info().and_then(|i| i.message.clone());
            format!(
                "shard has failed to be restored from the snapshot [{}:{}/{}] because of [{}] - manually close or delete the index [{}] in order to retry to restore the snapshot again or use the reroute API to force the allocation of an empty primary shard",
                source.repository,
                source.snapshot_name,
                source.snapshot_uuid,
                details.as_deref().unwrap_or("null"),
                copy.shard.index.name
            )
        }))
    }

    fn can_force_allocate_primary(
        &self,
        copy: &Copy,
        node: &RoutingNode,
        round: &RoutingAllocation<'_>,
    ) -> Answer {
        self.can_allocate_on(copy, node, round)
    }
}
