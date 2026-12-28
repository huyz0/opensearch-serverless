//! The replica operation permit every replica phase takes before it acts
//! on a stock copy held here (`IndexShard.acquireReplicaOperationPermit` at
//! 3.10.0), open or recovering with its engine open.
//!
//! A request naming another allocation id is a shard not held here, as
//! Java answers it. An older primary term is refused
//! as too old. A newer term means the primary was promoted, which this
//! member does not follow yet, so it is refused too, and the primary fails
//! the copy. The request's global checkpoint is then taken unless it is
//! past the copy's persisted local checkpoint
//! (`updateGlobalCheckpointOnReplica`), as a recovering copy gets it.

use std::sync::Arc;

use oss_stock_wire::bulk::{Concrete, ReplicaResponse, Target};
use oss_stock_wire::shard::ShardId;
use oss_transport::exception::RemoteException;

use super::super::shard_actions::refuse;
use super::shards::{StockShards, lock};
use super::slot::Slot;

/// Why a replica phase under a newer primary term is refused.
pub(crate) const PROMOTION_LATER: &str =
    "a Rust stock replica does not follow a promoted primary yet";

/// The shard, copy, term and global checkpoint a replica phase names.
pub(super) struct Asked {
    pub(super) shard: ShardId,
    pub(super) allocation_id: String,
    pub(super) primary_term: i64,
    pub(super) global_checkpoint: i64,
}

impl Asked {
    /// What `concrete`, a replica phase whose request names its shard
    /// through `target`, asks.
    ///
    /// # Errors
    ///
    /// A request naming no shard, or carrying no replica checkpoints.
    pub(super) fn of<R>(
        concrete: Concrete<R>,
        target: impl FnOnce(&R) -> &Target,
    ) -> Result<Self, RemoteException> {
        let Target::Full {
            shard: Some(shard), ..
        } = target(&concrete.request)
        else {
            // ALLOC: one message a refused request.
            return Err(refuse::unsupported(
                "a replica phase with no resolved shard".to_owned(),
            ));
        };
        let replica = concrete.replica.ok_or_else(|| {
            // ALLOC: one message a refused request.
            refuse::unsupported("a replica phase with no checkpoints".to_owned())
        })?;
        Ok(Self {
            // ALLOC: the shard id, once a request.
            shard: shard.clone(),
            allocation_id: concrete.target_allocation_id,
            primary_term: concrete.primary_term,
            global_checkpoint: replica.global_checkpoint,
        })
    }
}

/// Takes the permit `asked` names on the copy `shards` holds, then runs
/// `act` over the copy's slot, under its lock.
///
/// # Errors
///
/// The copy not held (or held under another allocation id), the term
/// refused, or `act`'s.
pub(super) fn with_permit<T>(
    shards: &Arc<StockShards>,
    asked: &Asked,
    act: impl FnOnce(&mut Slot) -> Result<T, RemoteException>,
) -> Result<T, RemoteException> {
    let shard = &asked.shard;
    let slot = shards.slot(shard).ok_or_else(|| refuse::not_held(shard))?;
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
    held.with_replica(|s| {
        // `updateGlobalCheckpointOnReplica`: a checkpoint past the copy's
        // own, as a recovering copy gets, is not taken.
        if asked.global_checkpoint <= s.seq_no_stats().local_checkpoint {
            s.set_global_checkpoint(asked.global_checkpoint);
        }
    });
    act(&mut held)
}

/// The copy's answer to a replica phase: its persisted local checkpoint
/// and the global checkpoint its translog synced (`ReplicaResponse`).
///
/// # Errors
///
/// The copy no longer open.
pub(super) fn answer(held: &mut Slot, shard: &ShardId) -> Result<ReplicaResponse, RemoteException> {
    held.with_replica(|s| ReplicaResponse {
        local_checkpoint: s.seq_no_stats().local_checkpoint,
        global_checkpoint: s.synced_global_checkpoint(),
    })
    .ok_or_else(|| refuse::not_held(shard))
}

/// An engine failure on the copy, as the primary is told it: the copy then
/// fails.
pub(super) fn failed(
    e: &oss_stock_engine::engine::EngineError,
    shard: &ShardId,
) -> RemoteException {
    // ALLOC: one message a failed replica phase.
    refuse::on(refuse::illegal_state(e.to_string()), shard)
}
