//! A stock primary held here relocating to another node, as
//! `IndexShard.relocated` runs it at 3.10.0 once the target's recovery is
//! finalized: the primary's operation permits are blocked and drained, the
//! group is frozen and its context handed to the target
//! (`handoff_primary_context`), and the copy then leads no more.
//!
//! A relocated copy refuses primary work as Java's does: a write or a
//! broadcast is answered with `NodeClosedException`, which the Java
//! coordinator routes again on a later state, by when the manager has
//! started the target. It still takes the target's replica phases until
//! the state drops it. A handoff that fails leaves the copy the primary;
//! a relocation cancelled after the handoff fails the copy
//! (`IndexShardRelocatedException`), since the target may lead already.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::routing::shard::{ShardRouting, state};
use oss_stock_wire::recovery::StartRecoveryRequest;
use oss_stock_wire::recovery::handoff::{
    CheckpointState, HandoffPrimaryContextRequest, PrimaryContext,
};
use oss_stock_wire::shard::ShardId;
use oss_transport::exception::RemoteException;
use oss_transport::stream::{Output, TaskId};

use super::super::shard_actions::refuse;
use super::permits::{Blocked, Permit};
use super::primary_group::Group;
use super::primary_writes::Report;
use super::shards::{StockShards, lock, lock_now};
use super::slot::Slot;

/// How long a handoff waits for the operations under way to finish
/// (`IndexShard.relocated`'s 30 minutes).
const DRAIN: Duration = Duration::from_secs(30 * 60);

/// The failure report of a relocated copy whose relocation was cancelled.
const RELOCATED: Report = Report {
    action: "relocation hand-off",
    mark_as_stale: false,
};

/// The context a handoff sends, its routing the applied state's table.
pub(super) type Handoff = HandoffPrimaryContextRequest<Vec<ShardRouting>>;

/// Whether `state` shows `own` relocating as the primary of `shard`, to
/// `target` when named (`verifyRelocatingState`).
fn relocating(state: &ClusterState, shard: &ShardId, own: &str, target: Option<&str>) -> bool {
    copies(state, shard).is_some_and(|copies| {
        copies.iter().any(|c| {
            c.primary
                && c.state == state::RELOCATING
                && c.allocation_id.as_ref().is_some_and(|id| {
                    id.id == own && target.is_none_or(|t| id.relocation_id.as_deref() == Some(t))
                })
        })
    })
}

/// Whether `state` routes the copy `own` of `shard` at all.
fn held_in(state: &ClusterState, shard: &ShardId, own: &str) -> bool {
    copies(state, shard).is_some_and(|copies| {
        copies
            .iter()
            .any(|c| c.allocation_id.as_ref().is_some_and(|id| id.id == own))
    })
}

fn copies<'a>(state: &'a ClusterState, shard: &ShardId) -> Option<&'a [ShardRouting]> {
    let table = state
        .routing_table
        .indices
        .get(&shard.index.name)
        .filter(|t| t.index.uuid == shard.index.uuid)?;
    Some(table.shards.get(&shard.id)?.shards.as_slice())
}

/// `IndexShardRoutingTable.Builder.writeTo`: the index, the shard number,
/// then each copy in its thin form.
pub(super) fn write_routing(
    shard: &ShardId,
) -> impl Fn(&Vec<ShardRouting>, &mut Output<'_>) -> Result<(), oss_stock_wire::Error> + '_ {
    move |copies, out| {
        out.string(&shard.index.name)?;
        out.string(&shard.index.uuid)?;
        out.vint(shard.id)?;
        out.count(copies.len())?;
        for copy in copies {
            copy.write(out).map_err(|e| {
                // ALLOC: one message a refused handoff.
                oss_stock_wire::Error::unsupported("a handed-off routing", e.to_string())
            })?;
        }
        Ok(())
    }
}

fn failed(why: impl std::fmt::Display) -> RemoteException {
    // ALLOC: one message a failed handoff.
    refuse::illegal_state(format!(
        "the relocation hand-off failed on its source: {why}"
    ))
}

impl StockShards {
    /// An operation permit of the primary of `shard` held here; `None` for
    /// a copy held here that is no primary, or none held.
    ///
    /// # Errors
    ///
    /// The primary relocated, or blocked for its handoff: a retry on a
    /// later state. A relocated copy whose relocation the applied state
    /// cancelled is failed first.
    pub(super) fn primary_permit(
        &self,
        shard: &ShardId,
    ) -> Result<Option<Permit>, RemoteException> {
        let Some(slot) = self.slot(shard) else {
            return Ok(None);
        };
        // The group only: a segment a bulk builds need not be waited for.
        let mut held = lock_now(&slot);
        let Some(relocated) = held.group.as_ref().map(Group::is_relocated) else {
            return Ok(None);
        };
        if relocated {
            let state = self.recoveries.committed.get();
            // ALLOC: the copy's id, once a refused request.
            let own = held.allocation_id.clone();
            let to = held.group.as_ref().and_then(Group::handed_to);
            // `IndexShardRelocatedException`: any change to the copy's
            // relocation once handed off, a cancel or a new target; a copy
            // the state dropped relocated as planned.
            let cancelled = state.as_deref().is_some_and(|s| {
                held_in(s, shard, &own) && !relocating(s, shard, &own, Some(to.unwrap_or("")))
            });
            let report = cancelled && held.group.as_mut().is_some_and(Group::take_failure_report);
            drop(held);
            if report
                && !self.fail_relocated(shard, &own)
                && let Some(group) = lock(&slot).group.as_mut()
            {
                group.owe_failure_report();
            }
            // ALLOC: one message a refused request.
            return Err(refuse::retry_after_next_state(format!(
                "primary [{own}] relocated to another node"
            )));
        }
        let permits = Arc::clone(&held.permits);
        // Taken under the copy's lock, so a handoff completing under it
        // never finds a permit it did not wait for.
        let permit = permits.acquire();
        drop(held);
        permit.map(Some).ok_or_else(|| {
            refuse::retry_after_next_state(
                // ALLOC: one message a refused request.
                "the primary is handing off to its relocation target".to_owned(),
            )
        })
    }

    /// Reports the relocated copy `own` failed: the manager cancelled its
    /// relocation after its context was handed off. With no term, as a
    /// copy failing itself does (`localShardFailed`). Whether the manager
    /// took the report.
    fn fail_relocated(&self, shard: &ShardId, own: &str) -> bool {
        oss_obs::warn!(
            "stock primary relocated and its relocation cancelled: failing the copy",
            index = shard.index.name.as_str(),
            shard = shard.id,
            allocation_id = own
        );
        let cause = refuse::illegal_state(
            // ALLOC: one message a failed copy.
            format!("shard relocated, its relocation cancelled: [{own}]"),
        );
        let reported = self.fail_copy((shard, 0), (own, None, Some(&cause)), RELOCATED);
        if let Err(e) = &reported {
            oss_obs::warn!(
                "the manager did not fail a relocated stock primary",
                index = shard.index.name.as_str(),
                shard = shard.id,
                // ALLOC: one reason a report not taken.
                reason = format!("{e:?}").as_str()
            );
        }
        reported.is_ok()
    }

    /// Blocks the primary's permits, waits for the operations under way,
    /// then freezes the group for `start`'s target: the context to hand it,
    /// and the block, held until [`StockShards::handed_off`].
    ///
    /// # Errors
    ///
    /// The operations not finishing in time, the copy replaced or no longer
    /// relocating to the target, or the target untracked.
    fn begin_handoff(
        &self,
        slot: &Arc<Mutex<Slot>>,
        start: &StartRecoveryRequest,
    ) -> Result<(Handoff, Blocked), RemoteException> {
        let shard = &start.shard;
        let target = start.target_allocation_id.as_str();
        let permits = Arc::clone(&lock(slot).permits);
        let blocked = permits
            .block(DRAIN)
            .ok_or_else(|| failed("the primary's operations did not finish in time"))?;
        let state = self
            .recoveries
            .committed
            .get()
            .ok_or_else(|| failed("no applied state"))?;
        if !self.slot(shard).is_some_and(|now| Arc::ptr_eq(&now, slot)) {
            return Err(failed("the primary's copy was closed"));
        }
        let mut held = lock(slot);
        let own = held.allocation_id.clone();
        if !relocating(&state, shard, &own, Some(target)) {
            return Err(failed("the primary no longer relocates to its target"));
        }
        let group = held
            .group
            .as_mut()
            .ok_or_else(|| failed("the copy is not the primary"))?;
        group.follow(&state, shard);
        let context = group.start_handoff(target).map_err(failed)?;
        drop(held);
        let request = HandoffPrimaryContextRequest {
            parent: TaskId::EMPTY,
            recovery_id: start.recovery_id,
            // ALLOC: the shard, once a handoff.
            shard: shard.clone(),
            context: PrimaryContext {
                cluster_state_version: context.cluster_state_version,
                // ALLOC: one entry a tracked copy, once a handoff.
                checkpoints: context
                    .checkpoints
                    .into_iter()
                    .map(|(id, c)| {
                        let at = CheckpointState {
                            local_checkpoint: c.local_checkpoint,
                            global_checkpoint: c.global_checkpoint,
                            in_sync: c.in_sync,
                            tracked: c.tracked,
                            replicated: c.replicated,
                        };
                        (id, at)
                    })
                    .collect(),
                // ALLOC: the shard's routing, once a handoff.
                routing: copies(&state, shard).map(<[_]>::to_vec).unwrap_or_default(),
            },
        };
        Ok((request, blocked))
    }

    /// Hands `slot`'s context to `start`'s target with `send`, holding
    /// the permits blocked meanwhile.
    ///
    /// # Errors
    ///
    /// As [`StockShards::begin_handoff`], or the handoff refused.
    pub(super) fn hand_off(
        &self,
        slot: &Arc<Mutex<Slot>>,
        start: &StartRecoveryRequest,
        send: impl FnOnce(&Handoff) -> Result<(), RemoteException>,
    ) -> Result<(), RemoteException> {
        let (request, blocked) = self.begin_handoff(slot, start)?;
        let sent = send(&request);
        self.handed_off((slot, start), sent, blocked)
    }

    /// Ends the handoff begun on `slot`: taken by the target, the copy is
    /// no longer the primary; refused, it stays the primary. The block is
    /// let go after.
    ///
    /// # Errors
    ///
    /// The handoff refused, as `sent` says, or the relocation cancelled
    /// while the context was sent.
    fn handed_off(
        &self,
        (slot, start): (&Mutex<Slot>, &StartRecoveryRequest),
        sent: Result<(), RemoteException>,
        blocked: Blocked,
    ) -> Result<(), RemoteException> {
        let (shard, target) = (&start.shard, start.target_allocation_id.as_str());
        let state = self.recoveries.committed.get();
        let mut held = lock(slot);
        // `verifyRelocatingState` again, under the lock the handoff
        // completes under.
        let still = state
            .as_deref()
            .is_some_and(|s| relocating(s, shard, &held.allocation_id, Some(target)));
        let sent = sent.and_then(|()| {
            if still {
                Ok(())
            } else {
                Err(failed(
                    "the relocation was cancelled while its context was sent",
                ))
            }
        });
        let Some(group) = held.group.as_mut() else {
            return sent;
        };
        match &sent {
            Ok(()) => {
                group.complete_handoff(target);
                oss_obs::info!(
                    "stock primary handed off to its relocation target",
                    index = shard.index.name.as_str(),
                    shard = shard.id
                );
            }
            Err(e) => {
                group.abort_handoff();
                oss_obs::warn!(
                    "stock primary relocation hand-off failed: still the primary",
                    index = shard.index.name.as_str(),
                    shard = shard.id,
                    // ALLOC: one reason a failed handoff.
                    reason = format!("{e:?}").as_str()
                );
            }
        }
        drop(held);
        drop(blocked);
        sent
    }
}
