//! The replica operation permit every replica phase takes before it acts
//! on a stock copy held here (`IndexShard.acquireReplicaOperationPermit` at
//! 3.10.0), open or recovering with its engine open.
//!
//! A request naming another allocation id is a shard not held here, as
//! Java answers it. An older primary term is refused
//! as too old. A newer term means a primary was promoted elsewhere: an
//! open copy takes the request's global checkpoint, resets to it when it
//! holds operations above it, and takes the term (`bumpPrimaryTerm`); a
//! copy still recovering is refused, as Java refuses a shard not started.
//! The request's global checkpoint is then taken unless it is past the
//! copy's persisted local checkpoint (`updateGlobalCheckpointOnReplica`),
//! as a recovering copy gets it.

use std::sync::Arc;

use oss_stock_wire::bulk::{Concrete, ReplicaResponse, Target};
use oss_stock_wire::shard::ShardId;
use oss_transport::exception::RemoteException;

use super::super::shard_actions::refuse;
use super::shards::{StockShards, lock};
use super::slot::Slot;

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
    if held
        .group
        .as_ref()
        .is_some_and(super::primary_group::Group::is_primary_mode)
    {
        // A copy in primary mode, a relocation target handed its context
        // included, takes no replica phase: Java only asserts this
        // (`assertReplicationTarget`).
        // ALLOC: one message a refused request.
        return Err(refuse::on(
            refuse::illegal_state("a primary takes no replica phase".to_owned()),
            shard,
        ));
    }
    if asked.primary_term > term
        && let Err(why) = follow(&mut held, asked)?
    {
        // `failShard("exception during primary term transition")`: the
        // copy is let go, and the data plane reports it failed.
        // ALLOC: one message a failed term transition.
        let reason = format!("exception during primary term transition: {why}");
        shards.lose((shard, &slot), held, &reason);
        // ALLOC: one message a failed term transition.
        return Err(refuse::on(refuse::illegal_state(why), shard));
    }
    held.with_replica(|s| {
        // `updateGlobalCheckpointOnReplica`: a checkpoint past the copy's
        // own, as a recovering copy gets, is not taken.
        if asked.global_checkpoint <= s.seq_no_stats().local_checkpoint {
            s.set_global_checkpoint(asked.global_checkpoint);
        }
    });
    let acted = act(&mut held);
    // An open engine that failed under the phase fails the copy here too,
    // not only with the primary, which may not fail it (a refresh or
    // flush). A copy still recovering is its recovery's to fail.
    let failure = held.with(|s| s.failure().map(str::to_owned)).flatten();
    if acted.is_err()
        && let Some(reason) = failure
    {
        shards.lose((shard, &slot), held, &reason);
    }
    acted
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

/// Follows a primary promoted elsewhere under the newer term `asked`
/// names (`innerAcquireReplicaOperationPermit`'s term transition): the
/// copy's operations above the global checkpoint, which the new primary
/// may not hold, are dropped by a reset, then its resync sends its own.
/// Answers `Err` inside when the transition failed, which fails the copy.
///
/// # Errors
///
/// The copy still recovering or leading a group here, which Java refuses
/// as a shard not started (an `IndexShardNotStartedException` carries the
/// shard's state, which this member's transport does not write, so it is
/// an illegal state here; the primary fails the copy on either).
fn follow(held: &mut Slot, asked: &Asked) -> Result<Result<(), String>, RemoteException> {
    let shard = &asked.shard;
    let state = if held.group.is_some() {
        Some("a primary")
    } else if !held.is_open() {
        Some("a copy still recovering")
    } else {
        None
    };
    if let Some(state) = state {
        // ALLOC: one message a refused request.
        return Err(refuse::on(
            refuse::illegal_state(format!(
                "{state} does not follow a newer primary term [{}]",
                asked.primary_term
            )),
            shard,
        ));
    }
    let (global_checkpoint, max_seq_no) = held
        .with(|s| {
            if asked.global_checkpoint <= s.seq_no_stats().local_checkpoint {
                s.set_global_checkpoint(asked.global_checkpoint);
            }
            let stats = s.seq_no_stats();
            (stats.global_checkpoint, stats.max_seq_no)
        })
        .ok_or_else(|| refuse::not_held(shard))?;
    oss_obs::info!(
        "stock replica detected a new primary",
        index = shard.index.name.as_str(),
        shard = shard.id,
        primary_term = asked.primary_term,
        global_checkpoint = global_checkpoint,
        max_seq_no = max_seq_no
    );
    if global_checkpoint < max_seq_no {
        let replayed = held.reset_to_global_checkpoint(asked.primary_term);
        if let Ok(replayed) = replayed {
            oss_obs::info!(
                "stock replica reset to its global checkpoint",
                index = shard.index.name.as_str(),
                shard = shard.id,
                replayed = replayed
            );
        }
        return Ok(replayed.map(|_| ()));
    }
    Ok(
        match held.with(|s| s.set_primary_term(asked.primary_term)) {
            Some(Ok(())) => Ok(()),
            Some(Err(e)) => Err(e.to_string()),
            // ALLOC: one message a failed term transition.
            None => Err("the copy is not open".to_owned()),
        },
    )
}
