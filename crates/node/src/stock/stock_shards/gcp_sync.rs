//! A stock primary held here telling its copies its global checkpoint, as
//! Java's `GlobalCheckpointSyncAction` does when its shard's upkeep asks:
//! a replica phase that writes nothing, to every tracked copy. Each answer
//! moves what the primary knows of the copy; a copy that fails stays as it
//! is (the base `ReplicasProxy` fails no copy), and the next interval tries
//! again.

use std::time::Duration;

use oss_stock_wire::bulk::{Concrete, ReplicaCheckpoints, ReplicationHeader, Target};
use oss_stock_wire::common::TimeValue;
use oss_stock_wire::replication::GlobalCheckpointSyncRequest;
use oss_stock_wire::replication::actions::GLOBAL_CHECKPOINT_SYNC_REPLICA;
use oss_stock_wire::shard::ShardId;
use oss_transport::stream::{Output, TaskId};

use super::shards::{StockShards, lock};

/// How long a copy's answer is waited for: the sync interval, so a copy
/// that does not answer holds the next primary's sync back no longer than
/// one interval.
const COPY_DEADLINE: Duration = Duration::from_secs(30);
/// The largest replica phase written: the header alone, well under it.
const MAX_FRAME: usize = 64 << 10;

/// `GlobalCheckpointSyncAction.Request(shardId)`: the replication fields
/// alone, with their defaults.
fn request(shard: &ShardId) -> GlobalCheckpointSyncRequest {
    GlobalCheckpointSyncRequest {
        header: ReplicationHeader {
            parent: TaskId::EMPTY,
            target: Target::Full {
                // ALLOC: the shard id and index name, once a sync.
                shard: Some(shard.clone()),
                index: shard.index.name.clone(),
            },
            wait_for_active_shards: -2,
            timeout: TimeValue::millis(60_000),
            routed_version: 0,
        },
    }
}

impl StockShards {
    /// Sends a global checkpoint sync's replica phase from the primary of
    /// `shard` held here to its copies, under a primary operation permit as
    /// Java's primary phase takes one, so no relocation hand-off overlaps
    /// it and a relocated primary sends none; whether any copy was asked.
    pub(super) fn sync_global_checkpoint(&self, shard: &ShardId) -> bool {
        let permit = self.primary_permit(shard);
        if let Some(slot) = self.slot(shard) {
            lock(&slot).upkeep.sync_queued = false;
        }
        let Ok(Some(_permit)) = permit else {
            return false;
        };
        let state = self.recoveries.committed.get();
        let Some(plan) = self.plan(shard, state.as_deref()) else {
            return false;
        };
        if plan.targets.is_empty() {
            return false;
        }
        let mut phase = Concrete {
            target_allocation_id: String::new(),
            primary_term: plan.term,
            replica: Some(ReplicaCheckpoints {
                global_checkpoint: plan.global_checkpoint,
                max_seq_no_of_updates_or_deletes: plan.max_seq_no,
            }),
            request: request(shard),
        };
        // ALLOC: one replica phase a copy, each bounded by MAX_FRAME.
        let mut bodies = Vec::with_capacity(plan.targets.len());
        for target in &plan.targets {
            phase.target_allocation_id.clone_from(&target.allocation_id);
            let mut body = Vec::new();
            let written = phase.write(&mut Output::new(&mut body, MAX_FRAME), |r, out| {
                r.write(out)
            });
            if let Err(e) = written {
                oss_obs::warn!(
                    "stock global checkpoint sync not written",
                    index = shard.index.name.as_str(),
                    shard = shard.id,
                    why = e.to_string().as_str()
                );
                return false;
            }
            bodies.push(body);
        }
        let answers = self.send_all(
            (shard, GLOBAL_CHECKPOINT_SYNC_REPLICA, COPY_DEADLINE),
            &plan.targets,
            &bodies,
        );
        drop(bodies);
        let _ = self.settle((shard, &plan), answers, None);
        true
    }
}
