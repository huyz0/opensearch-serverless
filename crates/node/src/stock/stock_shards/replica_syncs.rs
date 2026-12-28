//! The replica phase of the checkpoint and lease syncs a primary sends its
//! copies (`GlobalCheckpointSyncAction`, `RetentionLeaseSyncAction`,
//! `RetentionLeaseBackgroundSyncAction` at 3.10.0), taken by a stock
//! replica held here, open or recovering with its engine open.
//!
//! As `acquireReplicaOperationPermit` does, each is checked against the
//! copy held: another allocation id is a shard not held here, an older
//! primary term is refused as too old. A newer term means the primary was
//! promoted, which this member does not follow yet, so it is refused too,
//! and the primary fails the copy. The request's global checkpoint is
//! taken unless it is past the copy's persisted local checkpoint
//! (`updateGlobalCheckpointOnReplica`); a checkpoint sync also syncs the
//! translog (`maybeSyncTranslog`). Each answers the copy's persisted local
//! and synced global checkpoints (`ReplicaResponse`).
//!
//! The leases a lease sync carries are not kept: Java persists them on a
//! replica only for when it is promoted, which this member does not do yet.

use std::sync::Arc;

use oss_stock_wire::bulk::{Concrete, ReplicaResponse, Target};
use oss_stock_wire::replication::actions::{
    GLOBAL_CHECKPOINT_SYNC_REPLICA, RETENTION_LEASE_BACKGROUND_SYNC_REPLICA,
    RETENTION_LEASE_SYNC_REPLICA,
};
use oss_stock_wire::replication::{
    GlobalCheckpointSyncRequest, RetentionLeaseBackgroundSyncRequest, RetentionLeaseSyncRequest,
    read_concrete,
};
use oss_stock_wire::shard::ShardId;
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Handlers, Request};
use oss_transport::stream::{Input, Output};

use super::super::shard_actions::refuse;
use super::shards::{StockShards, lock};

/// Why a sync under a newer primary term is refused.
pub(crate) const PROMOTION_LATER: &str =
    "a Rust stock replica does not follow a promoted primary yet";

/// The handler of one sync's replica phase.
struct Sync {
    shards: Arc<StockShards>,
    action: &'static str,
}

/// Adds the replica phases of the syncs, answered from `shards`.
pub(crate) fn add(handlers: &mut Handlers, shards: &Arc<StockShards>) {
    for action in [
        GLOBAL_CHECKPOINT_SYNC_REPLICA,
        RETENTION_LEASE_SYNC_REPLICA,
        RETENTION_LEASE_BACKGROUND_SYNC_REPLICA,
    ] {
        handlers.insert(
            action.to_owned(),
            Arc::new(Sync {
                shards: Arc::clone(shards),
                action,
            }),
        );
    }
}

/// The shard, copy, term and global checkpoint a request names.
struct Asked {
    shard: ShardId,
    allocation_id: String,
    primary_term: i64,
    global_checkpoint: i64,
}

fn asked<R>(
    concrete: Concrete<R>,
    target: impl FnOnce(&R) -> &Target,
) -> Result<Asked, RemoteException> {
    let Target::Full {
        shard: Some(shard), ..
    } = target(&concrete.request)
    else {
        // ALLOC: one message a refused request.
        return Err(refuse::unsupported(
            "a sync with no resolved shard".to_owned(),
        ));
    };
    let replica = concrete
        .replica
        .ok_or_else(|| refuse::unsupported("a replica phase with no checkpoints".to_owned()))?;
    Ok(Asked {
        // ALLOC: the shard id, once a request.
        shard: shard.clone(),
        allocation_id: concrete.target_allocation_id,
        primary_term: concrete.primary_term,
        global_checkpoint: replica.global_checkpoint,
    })
}

fn read(action: &str, message: &[u8]) -> Result<Asked, RemoteException> {
    let mut input = Input::new(message);
    let malformed = |e: oss_stock_wire::Error| refuse::malformed(&e);
    match action {
        GLOBAL_CHECKPOINT_SYNC_REPLICA => asked(
            read_concrete(&mut input, true, GlobalCheckpointSyncRequest::read)
                .map_err(malformed)?,
            |r| &r.header.target,
        ),
        RETENTION_LEASE_SYNC_REPLICA => asked(
            read_concrete(&mut input, true, RetentionLeaseSyncRequest::read).map_err(malformed)?,
            |r| &r.header.target,
        ),
        _ => asked(
            read_concrete(&mut input, true, RetentionLeaseBackgroundSyncRequest::read)
                .map_err(malformed)?,
            |r| &r.header.target,
        ),
    }
}

impl Handler for Sync {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let asked = read(self.action, request.message)?;
        let shard = &asked.shard;
        let slot = self
            .shards
            .slot(shard)
            .ok_or_else(|| refuse::not_held(shard))?;
        let mut held = lock(&slot);
        let term = held
            .with_replica(|s| s.shard().primary_term())
            .ok_or_else(|| refuse::not_held(shard))?;
        if held.allocation_id != asked.allocation_id {
            return Err(refuse::other_copy(
                shard,
                (&asked.allocation_id, asked.primary_term),
                (&held.allocation_id, term),
            ));
        }
        if asked.primary_term < term {
            // ALLOC: one message a refused request.
            return Err(refuse::on(
                refuse::illegal_state(format!(
                    "operation primary term [{}] is too old (current [{term}])",
                    asked.primary_term
                )),
                shard,
            ));
        }
        if asked.primary_term > term {
            // ALLOC: one message a refused request.
            return Err(refuse::on(
                refuse::illegal_state(format!(
                    "{PROMOTION_LATER}: operation primary term [{}], held [{term}]",
                    asked.primary_term
                )),
                shard,
            ));
        }
        let sync = self.action == GLOBAL_CHECKPOINT_SYNC_REPLICA;
        let answer = held
            .with_replica(|s| {
                // `updateGlobalCheckpointOnReplica`: a checkpoint past the
                // copy's own, as a recovering copy gets, is not taken.
                if asked.global_checkpoint <= s.seq_no_stats().local_checkpoint {
                    s.set_global_checkpoint(asked.global_checkpoint);
                }
                if sync {
                    s.sync()?;
                }
                Ok::<_, oss_stock_engine::engine::EngineError>(ReplicaResponse {
                    local_checkpoint: s.seq_no_stats().local_checkpoint,
                    global_checkpoint: s.synced_global_checkpoint(),
                })
            })
            .ok_or_else(|| refuse::not_held(shard))?
            // ALLOC: one message a failed sync.
            .map_err(|e| refuse::on(refuse::illegal_state(e.to_string()), shard))?;
        drop(held);
        answer.write(out).map_err(|e| refuse::malformed(&e))
    }
}
