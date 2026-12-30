//! `RestoreInProgressAllocationDecider`: a copy restoring from a snapshot
//! starts only while its restore is running.
//!
//! Rounds with a restore in progress are refused, so a restore from the
//! API here has always ended, as Java finds it when the restore entry is
//! gone.

use oss_stock_cluster_state::routing::recovery::RecoverySource;

use super::{Answer, Decider};
use crate::allocation::RoutingAllocation;
use crate::copy::Copy;
use crate::decision::Kind;
use crate::error::AllocationError;
use crate::nodes::RoutingNode;

const NAME: &str = "restore_in_progress";
const NO_API_RESTORE: &str = "_no_api_";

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
        if round.state().customs.contains_key("restore") {
            return Err(AllocationError::unsupported(
                "allocation during a snapshot restore",
                "the state carries restore entries",
            ));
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
