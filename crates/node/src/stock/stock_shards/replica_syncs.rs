//! The replica phase of the checkpoint and lease syncs a primary sends its
//! copies (`GlobalCheckpointSyncAction`, `RetentionLeaseSyncAction`,
//! `RetentionLeaseBackgroundSyncAction` at 3.10.0), taken by a stock
//! replica held here under the replica permit (`replica_permit`). A
//! checkpoint sync also syncs the translog (`maybeSyncTranslog`). Each
//! answers the copy's persisted local and synced global checkpoints.
//!
//! A lease sync's leases are taken when they supersede the replica's and
//! persisted (`updateRetentionLeasesOnReplica`, `persistRetentionLeases`),
//! so a copy promoted or handed its primary's context, or listed to the
//! gateway allocator, has them; one not persisted fails the replica phase,
//! as Java's `WriteStateException` does.

use std::sync::Arc;

use oss_stock_wire::replication::actions::{
    GLOBAL_CHECKPOINT_SYNC_REPLICA, RETENTION_LEASE_BACKGROUND_SYNC_REPLICA,
    RETENTION_LEASE_SYNC_REPLICA,
};
use oss_stock_wire::replication::{
    GlobalCheckpointSyncRequest, RetentionLeaseBackgroundSyncRequest, RetentionLeaseSyncRequest,
    RetentionLeases, read_concrete,
};
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Handlers, Request};
use oss_transport::stream::{Input, Output};

use super::super::shard_actions::refuse;
use super::lease_state;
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

/// The leases a request decoded, moved out of it.
fn taken(leases: &mut RetentionLeases) -> RetentionLeases {
    std::mem::replace(
        leases,
        RetentionLeases {
            primary_term: 0,
            version: 0,
            leases: Vec::new(),
        },
    )
}

/// What a sync asks, and the leases a lease sync carries.
fn read(action: &str, message: &[u8]) -> Result<(Asked, Option<RetentionLeases>), RemoteException> {
    let mut input = Input::new(message);
    let malformed = |e: oss_stock_wire::Error| refuse::malformed(&e);
    match action {
        GLOBAL_CHECKPOINT_SYNC_REPLICA => {
            let concrete = read_concrete(&mut input, true, GlobalCheckpointSyncRequest::read)
                .map_err(malformed)?;
            Ok((Asked::of(concrete, |r| &r.header.target)?, None))
        }
        RETENTION_LEASE_SYNC_REPLICA => {
            let mut concrete = read_concrete(&mut input, true, RetentionLeaseSyncRequest::read)
                .map_err(malformed)?;
            let leases = taken(&mut concrete.request.leases);
            Ok((Asked::of(concrete, |r| &r.header.target)?, Some(leases)))
        }
        _ => {
            let mut concrete =
                read_concrete(&mut input, true, RetentionLeaseBackgroundSyncRequest::read)
                    .map_err(malformed)?;
            let leases = taken(&mut concrete.request.leases);
            Ok((Asked::of(concrete, |r| &r.header.target)?, Some(leases)))
        }
    }
}

impl Handler for Sync {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let (asked, leases) = read(self.action, request.message)?;
        let shard = &asked.shard;
        let leases = leases
            .map(|l| lease_state::from_wire(&l))
            .transpose()
            .map_err(|why| refuse::on(refuse::illegal_state(why), shard))?;
        let answer = with_permit(&self.shards, &asked, |held| {
            match leases {
                None => {
                    held.with_replica(|s| s.sync())
                        .ok_or_else(|| refuse::not_held(shard))?
                        .map_err(|e| failed(&e, shard))?;
                }
                Some(leases) => {
                    held.leases.take(leases);
                    lease_state::persist(held, shard)?;
                }
            }
            answer(held, shard)
        })?;
        answer.write(out).map_err(|e| refuse::malformed(&e))
    }
}
