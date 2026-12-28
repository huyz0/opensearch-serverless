//! The replica phase of the checkpoint and lease syncs a primary sends its
//! copies (`GlobalCheckpointSyncAction`, `RetentionLeaseSyncAction`,
//! `RetentionLeaseBackgroundSyncAction` at 3.10.0), taken by a stock
//! replica held here under the replica permit (`replica_permit`). A
//! checkpoint sync also syncs the translog (`maybeSyncTranslog`). Each
//! answers the copy's persisted local and synced global checkpoints.
//!
//! The leases a lease sync carries are not kept: Java persists them on a
//! replica only for when it is promoted, which this member does not do yet.

use std::sync::Arc;

use oss_stock_wire::replication::actions::{
    GLOBAL_CHECKPOINT_SYNC_REPLICA, RETENTION_LEASE_BACKGROUND_SYNC_REPLICA,
    RETENTION_LEASE_SYNC_REPLICA,
};
use oss_stock_wire::replication::{
    GlobalCheckpointSyncRequest, RetentionLeaseBackgroundSyncRequest, RetentionLeaseSyncRequest,
    read_concrete,
};
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Handlers, Request};
use oss_transport::stream::{Input, Output};

use super::super::shard_actions::refuse;
use super::replica_permit::{Asked, answer, failed, with_permit};
use super::shards::StockShards;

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

fn read(action: &str, message: &[u8]) -> Result<Asked, RemoteException> {
    let mut input = Input::new(message);
    let malformed = |e: oss_stock_wire::Error| refuse::malformed(&e);
    match action {
        GLOBAL_CHECKPOINT_SYNC_REPLICA => Asked::of(
            read_concrete(&mut input, true, GlobalCheckpointSyncRequest::read)
                .map_err(malformed)?,
            |r| &r.header.target,
        ),
        RETENTION_LEASE_SYNC_REPLICA => Asked::of(
            read_concrete(&mut input, true, RetentionLeaseSyncRequest::read).map_err(malformed)?,
            |r| &r.header.target,
        ),
        _ => Asked::of(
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
        let sync = self.action == GLOBAL_CHECKPOINT_SYNC_REPLICA;
        let answer = with_permit(&self.shards, &asked, |held| {
            if sync {
                held.with_replica(|s| s.sync())
                    .ok_or_else(|| refuse::not_held(shard))?
                    .map_err(|e| failed(&e, shard))?;
            }
            answer(held, shard)
        })?;
        answer.write(out).map_err(|e| refuse::malformed(&e))
    }
}
