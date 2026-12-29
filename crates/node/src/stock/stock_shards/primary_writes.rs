//! A stock primary held here sending each bulk it applied to the other
//! copies of its replication group, as Java's `ReplicationOperation` does:
//! in-sync copies the routing no longer assigns are first marked stale
//! with the manager (`markUnavailableShardsAsStale`), then the same shard
//! bulk, each item carrying the primary's result, goes to every tracked
//! copy under the primary's term, its global checkpoint and its max
//! sequence number. Each copy's answer moves the primary's global
//! checkpoint. A copy that fails the phase is reported failed to the
//! manager, marked stale, before the bulk is answered
//! (`WriteActionReplicasProxy.failShardIfNeeded`), and counted a failure
//! unless it is a shard not available. The answer's shard info counts the
//! primary, the copies sent to, and the copies skipped: unassigned, or
//! assigned and not tracked yet.

use std::time::{Duration, Instant};

use oss_stock_cluster_state::ClusterState;
use oss_stock_wire::bulk::actions::BULK_SHARD_REPLICA;
use oss_stock_wire::bulk::{
    BulkShardRequest, BulkShardResponse, Concrete, ReplicaCheckpoints, ReplicaResponse,
    ShardFailure, ShardInfo,
};
use oss_stock_wire::cluster_shard::{FailedShardEntry, actions};
use oss_stock_wire::exception::WireException;
use oss_stock_wire::shard::ShardId;
use oss_transport::client::CallError;
use oss_transport::exception::RemoteException;
use oss_transport::stream::{Input, Output, TaskId};

use super::super::shard_actions::refuse;
use super::super::shard_actions::replicate::{Broadcast, Replicate};
use super::primary_group::Target;
use super::shards::{StockShards, lock};

/// How long a replica phase may take: Java sets none, a copy that never
/// answers holds the bulk until its node leaves; this one is failed.
const REPLICA_DEADLINE: Duration = Duration::from_secs(300);
/// How long the manager may take to fail a copy, asked again until then
/// as Java's `ShardStateAction` asks again on a manager change.
#[cfg(not(test))]
const REPORT_DEADLINE: Duration = Duration::from_secs(30);
/// Shorter in tests, which ask a manager that never takes the report.
#[cfg(test)]
const REPORT_DEADLINE: Duration = Duration::from_millis(400);
/// The first and the longest wait between two asks of the manager.
const REPORT_BACKOFF: (Duration, Duration) = (Duration::from_millis(100), Duration::from_secs(2));
/// The largest replica phase or report written: the transport's frame
/// bound, which the coordinator's shard bulk already met.
const MAX_FRAME: usize = oss_transport::server::DEFAULT_MAX_FRAME_BYTES;

/// What a bulk is sent with, read from the primary under its lock.
pub(super) struct Plan {
    pub(super) own: String,
    pub(super) term: i64,
    pub(super) global_checkpoint: i64,
    pub(super) max_seq_no: i64,
    pub(super) targets: Vec<Target>,
    skipped: usize,
    stale: Vec<String>,
}

impl Plan {
    /// The in-sync copies the routing no longer assigns.
    pub(super) fn stale(&self) -> &[String] {
        &self.stale
    }
}

/// A copy the manager is asked to fail: its allocation id, its node when
/// assigned, and why (none for an in-sync copy no longer assigned).
type Failing<'a> = (&'a str, Option<&'a str>, Option<&'a RemoteException>);

/// What a failed copy is reported to the manager for: the replica phase
/// it failed, and whether it is marked stale (a write's replica phase:
/// yes; a resync's: no, as Java's `ResyncActionReplicasProxy` keeps such a
/// copy in sync for a cluster restart).
#[derive(Debug, Clone, Copy)]
pub(super) struct Report {
    pub(super) action: &'static str,
    pub(super) mark_as_stale: bool,
}

/// A write's report: its replica phase, marked stale.
const WRITE_REPORT: Report = Report {
    action: BULK_SHARD_REPLICA,
    mark_as_stale: true,
};

/// A failed call, as the exception the primary records.
fn exception(e: CallError) -> RemoteException {
    match e {
        CallError::Remote(e) => e,
        // ALLOC: one message a copy whose node did not answer.
        other => refuse::illegal_state(format!("the replica's node did not answer: {other:?}")),
    }
}

/// `request`, its items carrying `response`'s results, as every copy's
/// replica phase but for the target's id.
fn replica_phase(
    plan: &Plan,
    request: &BulkShardRequest,
    response: &BulkShardResponse,
) -> Concrete<BulkShardRequest> {
    // ALLOC: the bulk once, its items' results beside them.
    let mut replica = request.clone();
    // Both list their items by position, in order.
    let mut results = response.items.iter().peekable();
    for item in replica.items.iter_mut().flatten() {
        while results.next_if(|r| r.id < item.id).is_some() {}
        item.primary_response = results.next_if(|r| r.id == item.id).cloned();
    }
    Concrete {
        target_allocation_id: String::new(),
        primary_term: plan.term,
        replica: Some(ReplicaCheckpoints {
            global_checkpoint: plan.global_checkpoint,
            max_seq_no_of_updates_or_deletes: plan.max_seq_no,
        }),
        request: replica,
    }
}

impl StockShards {
    /// The primary's term, checkpoints and targets after its bulk, its
    /// group following `state`; `None` when `shard` has no primary here.
    pub(super) fn plan(&self, shard: &ShardId, state: Option<&ClusterState>) -> Option<Plan> {
        let slot = self.slot(shard)?;
        let mut held = lock(&slot);
        held.with_primary(|engine, group| {
            if let Some(state) = state {
                group.follow(state, shard);
            }
            let stats = engine.seq_no_stats();
            let global_checkpoint = group.advance(stats.local_checkpoint);
            engine.set_global_checkpoint(global_checkpoint);
            let (targets, skipped) = group.targets();
            Plan {
                // ALLOC: the primary's id, once a bulk.
                own: group.own().to_owned(),
                term: engine.shard().primary_term(),
                global_checkpoint,
                // Not tracked apart: the larger max sequence number only
                // keeps a replica from skipping its version lookups.
                max_seq_no: stats.max_seq_no,
                targets,
                skipped,
                stale: group.unavailable_in_sync(),
            }
        })
    }

    /// Takes a copy's answer into the primary's group, if the copy held
    /// is still the primary the bulk was sent from.
    fn answered(
        &self,
        (shard, plan): (&ShardId, &Plan),
        target: &Target,
        answer: &ReplicaResponse,
    ) {
        let Some(slot) = self.slot(shard) else {
            return;
        };
        let mut held = lock(&slot);
        held.with_primary(|engine, group| {
            if group.own() != plan.own || engine.shard().primary_term() != plan.term {
                return;
            }
            let global = group.answered(
                &target.allocation_id,
                answer.local_checkpoint,
                answer.global_checkpoint,
            );
            engine.set_global_checkpoint(global);
        });
    }

    /// Sends the replica phase `body` of `action` to `target`.
    fn send(
        &self,
        action: &'static str,
        target: &Target,
        body: &[u8],
        deadline: Instant,
    ) -> Result<ReplicaResponse, RemoteException> {
        let state = self.recoveries.committed.get();
        let node = state
            .as_ref()
            .and_then(|s| s.nodes.nodes.get(&target.node_id))
            .ok_or_else(|| exception(CallError::Unreached))?;
        let answer = self
            .recoveries
            .peers
            .call(node, action, body, deadline)
            .map_err(exception)?;
        ReplicaResponse::read(&mut Input::new(&answer)).map_err(|e| refuse::malformed(&e))
    }

    /// Asks the manager to fail a copy, as `report` says, until it takes
    /// the report or the report's deadline passes. A copy with no node is
    /// an in-sync copy no longer assigned, when marked stale, or the
    /// primary itself.
    pub(super) fn fail_copy(
        &self,
        (shard, term): (&ShardId, i64),
        (allocation_id, node, cause): Failing<'_>,
        report: Report,
    ) -> Result<(), RemoteException> {
        let action = report.action;
        let entry = FailedShardEntry {
            parent: TaskId::EMPTY,
            // ALLOC: the shard and copy, once a failed copy.
            shard: shard.clone(),
            allocation_id: allocation_id.to_owned(),
            primary_term: term,
            // ALLOC: one message a failed copy.
            message: match node {
                Some(node) => {
                    format!("failed to perform {action} on replica [{allocation_id}] on [{node}]")
                }
                None if report.mark_as_stale => "marking unavailable shards as stale".to_owned(),
                None => format!("failed to perform {action} as primary [{allocation_id}]"),
            },
            failure: cause.map(|c| WireException::new(refuse::writable(c))),
            mark_as_stale: report.mark_as_stale,
        };
        // ALLOC: one report a failed copy, bounded as MAX_FRAME says.
        let mut body = Vec::new();
        entry
            .write(&mut Output::new(&mut body, MAX_FRAME))
            .map_err(|e| refuse::malformed(&e))?;
        let now = Instant::now();
        let deadline = now.checked_add(REPORT_DEADLINE).unwrap_or(now);
        let mut wait = REPORT_BACKOFF.0;
        loop {
            let asked = self.recoveries.committed.get().and_then(|state| {
                let manager = state.nodes.cluster_manager.as_ref()?;
                let node = state.nodes.nodes.get(manager)?;
                Some(
                    self.recoveries
                        .peers
                        .call(node, actions::FAILURE, &body, deadline),
                )
            });
            let why = match asked {
                Some(Ok(_)) => return Ok(()),
                // ALLOC: one message a refused ask of the manager.
                Some(Err(e)) => format!("{e:?}"),
                None => "no elected manager".to_owned(),
            };
            if Instant::now()
                .checked_add(wait)
                .is_none_or(|t| t >= deadline)
            {
                oss_obs::warn!(
                    "stock primary could not fail a replica",
                    index = shard.index.name.as_str(),
                    shard = shard.id,
                    allocation_id = allocation_id,
                    reason = why.as_str()
                );
                // ALLOC: one message a report the manager did not take.
                let message = format!("the manager did not fail replica [{allocation_id}]: {why}");
                return Err(refuse::unavailable(shard, &message));
            }
            std::thread::sleep(wait);
            wait = wait.saturating_mul(2).min(REPORT_BACKOFF.1);
        }
    }

    /// Each target's answer to `bodies`, the replica phases of `action`,
    /// sent at once, each waited for at most `wait`.
    pub(super) fn send_all(
        &self,
        (action, wait): (&'static str, Duration),
        targets: &[Target],
        bodies: &[Vec<u8>],
    ) -> Vec<Result<ReplicaResponse, RemoteException>> {
        let now = Instant::now();
        let deadline = now.checked_add(wait).unwrap_or(now);
        if let ([target], [body]) = (targets, bodies) {
            // ALLOC: one answer, the only copy of the group.
            return vec![self.send(action, target, body, deadline)];
        }
        // ALLOC: one answer a copy of the group, sent from a thread each.
        std::thread::scope(|scope| {
            let sends: Vec<_> = targets
                .iter()
                .zip(bodies)
                .map(|(target, body)| {
                    std::thread::Builder::new()
                        .name("stock-replicate".to_owned())
                        .spawn_scoped(scope, move || self.send(action, target, body, deadline))
                        .map_err(|_| (target, body))
                })
                .collect();
            sends
                .into_iter()
                .map(|send| match send {
                    Ok(thread) => thread.join().unwrap_or_else(|_| {
                        Err(refuse::illegal_state("a replica send panicked".to_owned()))
                    }),
                    // No thread to spare: sent from this one.
                    Err((target, body)) => self.send(action, target, body, deadline),
                })
                .collect()
        })
    }

    /// Takes each target's answer, reporting every copy that failed as
    /// `fail` says (none for a refresh or flush, whose failure leaves the
    /// copy as it is, as Java's `ReplicasProxy` does); the shard info, or
    /// the first report the manager did not take.
    pub(super) fn settle(
        &self,
        (shard, plan): (&ShardId, &Plan),
        answers: Vec<Result<ReplicaResponse, RemoteException>>,
        fail: Option<Report>,
    ) -> Result<ShardInfo, RemoteException> {
        let copies = plan.targets.len().saturating_add(plan.skipped);
        let mut info = ShardInfo {
            total: i32::try_from(copies.saturating_add(1)).unwrap_or(i32::MAX),
            successful: 1,
            failures: Vec::new(),
        };
        let mut unreported = None;
        for (target, answer) in plan.targets.iter().zip(answers) {
            let cause = match answer {
                Ok(answer) => {
                    self.answered((shard, plan), target, &answer);
                    info.successful = info.successful.saturating_add(1);
                    continue;
                }
                Err(cause) => cause,
            };
            oss_obs::warn!(
                "stock replica failed a replica phase",
                index = shard.index.name.as_str(),
                shard = shard.id,
                allocation_id = target.allocation_id.as_str(),
                node = target.node_id.as_str(),
                reason = cause.message.as_deref().unwrap_or("")
            );
            if !refuse::shard_not_available(&cause) {
                let written = refuse::writable(&cause);
                // ALLOC: one failure a copy that failed.
                info.failures.push(ShardFailure {
                    shard: shard.clone(),
                    node: Some(target.node_id.clone()),
                    status: written
                        .status
                        .clone()
                        .unwrap_or_else(|| "INTERNAL_SERVER_ERROR".to_owned()),
                    cause: WireException::new(written),
                    primary: false,
                });
            }
            let Some(report) = fail else {
                continue;
            };
            let failing = (
                target.allocation_id.as_str(),
                Some(target.node_id.as_str()),
                Some(&cause),
            );
            if let Err(e) = self.fail_copy((shard, plan.term), failing, report) {
                unreported.get_or_insert(e);
            }
        }
        unreported.map_or(Ok(info), Err)
    }
}

impl Replicate for StockShards {
    fn replicate(
        &self,
        shard: &ShardId,
        request: &BulkShardRequest,
        response: &mut BulkShardResponse,
    ) -> Result<(), RemoteException> {
        let state = self.recoveries.committed.get();
        let Some(plan) = self.plan(shard, state.as_deref()) else {
            return Ok(());
        };
        for stale in &plan.stale {
            self.fail_copy((shard, plan.term), (stale, None, None), WRITE_REPORT)?;
        }
        // ALLOC: one replica phase a copy, each bounded as MAX_FRAME says.
        let mut bodies = Vec::with_capacity(plan.targets.len());
        // With no copy to send to, the request is not copied into a phase.
        if !plan.targets.is_empty() {
            let mut phase = replica_phase(&plan, request, response);
            for target in &plan.targets {
                phase.target_allocation_id.clone_from(&target.allocation_id);
                let mut body = Vec::new();
                BulkShardRequest::write_concrete(&phase, &mut Output::new(&mut body, MAX_FRAME))
                    .map_err(|e| refuse::malformed(&e))?;
                bodies.push(body);
            }
        }
        let answers = self.send_all(
            (BULK_SHARD_REPLICA, REPLICA_DEADLINE),
            &plan.targets,
            &bodies,
        );
        drop(bodies);
        let info = self.settle((shard, &plan), answers, Some(WRITE_REPORT))?;
        for item in &mut response.items {
            if let Some(written) = item.response.as_mut() {
                written.shard_info = info.clone();
            }
        }
        response.shard_info = info;
        Ok(())
    }

    fn broadcast(
        &self,
        shard: &ShardId,
        asked: Broadcast,
        request: &[u8],
    ) -> Result<Option<ShardInfo>, RemoteException> {
        self.broadcast_to_copies(shard, asked, request)
    }

    fn permit(&self, shard: &ShardId) -> Result<Option<Box<dyn Send>>, RemoteException> {
        Ok(self
            .primary_permit(shard)?
            // ALLOC: one permit a primary operation.
            .map(|p| Box::new(p) as Box<dyn Send>))
    }
}
