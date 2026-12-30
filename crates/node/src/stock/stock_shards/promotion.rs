//! A stock replica held here promoted to primary, as Java's
//! `IndexShard.updateShardState` promotes one at 3.10.0: under the
//! copy's lock the engine takes the new term (rolling its translog), fills
//! the sequence numbers the old primary gave out and this copy never got
//! with no-ops (`fillSeqNoGaps`), and the copy leads its replication
//! group from the applied state. Then the primary-replica resync
//! (`PrimaryReplicaSyncer`) sends every operation above the global
//! checkpoint to the group's other copies as `resync[r]` in batches of
//! about 512 KiB, the first telling them to trim what an earlier term
//! wrote above it, as a write's replica phase: a copy that fails it is
//! reported to the manager, not marked stale (`ResyncActionReplicasProxy`).
//! A resync that cannot finish while the copy still leads fails the
//! primary with the manager, as Java's `failShard` does. Resyncs run on a
//! few threads of their own, in the order the promotions came; writes go
//! on meanwhile, at numbers above them.
//!
//! Before the gaps are filled, the translog's operations above the
//! processed checkpoint are replayed (`restoreLocalHistoryFromTranslog`):
//! a copy reset to its global checkpoint for a primary promoted elsewhere
//! gets back what the reset reverted.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use oss_stock_cluster_state::ClusterState;
use oss_stock_engine::engine::EngineError;
use oss_stock_engine::seqno::UNASSIGNED_SEQ_NO;
use oss_stock_engine::translog::{Operation as LocalOp, Snapshot};
use oss_stock_wire::bulk::{
    Concrete, RefreshPolicy, ReplicaCheckpoints, ReplicationHeader, Target,
};
use oss_stock_wire::common::TimeValue;
use oss_stock_wire::replication::ResyncReplicationRequest;
use oss_stock_wire::replication::actions::RESYNC_REPLICA;
use oss_stock_wire::shard::ShardId;
use oss_transport::stream::{Output, TaskId};

use super::super::data_plane::Assigned;
use super::super::shard_actions::refuse;
use super::primary_source::wire;
use super::primary_writes::Report;
use super::shards::{StockShards, lock};

/// `PrimaryReplicaSyncer.DEFAULT_CHUNK_SIZE`: a batch holds operations up
/// to this many bytes, and at least one.
#[cfg(not(test))]
const CHUNK_BYTES: usize = 512 * 1024;
/// One operation a batch in tests, which then see several.
#[cfg(test)]
const CHUNK_BYTES: usize = 1;
/// How many resyncs run at once on a member.
const RESYNC_THREADS: usize = 4;
/// A resync batch's failed copy: reported, not marked stale.
const RESYNC_REPORT: Report = Report {
    action: RESYNC_REPLICA,
    mark_as_stale: false,
};
/// How long a copy's resync batch may take, as a write's replica phase.
const BATCH_DEADLINE: Duration = Duration::from_secs(300);
/// The largest batch written: the transport's frame bound.
const MAX_FRAME: usize = oss_transport::server::DEFAULT_MAX_FRAME_BYTES;
/// `ReplicationRequest`'s default timeout, which a resync request keeps.
const DEFAULT_TIMEOUT_MS: i64 = 60_000;

/// The resync a promotion leaves to run.
pub(super) struct Resync {
    shard: ShardId,
    /// The promoted copy's allocation id.
    own: String,
    term: i64,
    /// The first sequence number sent: the global checkpoint's next.
    starting: i64,
    /// The operations from `starting`, none when there are none.
    snapshot: Option<Snapshot>,
    /// An operation read that did not fit the last batch.
    carried: Option<LocalOp>,
    max_seen_auto_id_timestamp: i64,
}

/// Why a resync stopped before its end.
enum Stop {
    /// The copy was closed, or no longer leads at the promotion's term.
    Closed,
    /// It could not go on: the primary is failed.
    Failed(String),
}

/// Promotes the replica `assigned` names to primary at its term; the
/// resync to run, `None` when the copy already leads its group.
///
/// # Errors
///
/// The copy not held here, another copy of the shard held, the copy still
/// recovering, or its engine failing the new term or a no-op.
pub(super) fn promote(
    stock: &StockShards,
    state: &ClusterState,
    assigned: &Assigned,
) -> Result<Option<Resync>, String> {
    let shard = &assigned.shard;
    let slot = stock
        .slot(shard)
        .ok_or_else(|| "the promoted copy is not held here".to_owned())?;
    let mut held = lock(&slot);
    if held.allocation_id != assigned.copy.allocation_id {
        // ALLOC: one message a refused promotion.
        return Err(format!(
            "another copy [{}] of the shard is held here",
            held.allocation_id
        ));
    }
    if held.group.is_some() {
        return Ok(None);
    }
    // Persisted first: the flag only orders the copies the manager may
    // choose after a restart, so a promotion that then fails is harmless.
    stock.persist(shard, (&assigned.copy.allocation_id, true))?;
    let term = assigned.copy.primary_term;
    let taken = held.with(|engine| -> Result<_, EngineError> {
        if engine.shard().primary_term() < term {
            engine.set_primary_term(term)?;
        }
        // A copy reset for a primary promoted elsewhere gets back what the
        // reset reverted, should that primary have failed before its
        // resync finished.
        engine.restore_local_history_from_translog()?;
        let starting = engine.seq_no_stats().global_checkpoint.saturating_add(1);
        engine.fill_seq_no_gaps(term)?;
        let max = engine.seq_no_stats().max_seq_no;
        let snapshot = if max >= starting {
            Some(engine.translog_snapshot(starting, max)?)
        } else {
            None
        };
        Ok((starting, snapshot, engine.max_unsafe_auto_id_timestamp()))
    });
    let (starting, snapshot, max_seen_auto_id_timestamp) = taken
        .ok_or_else(|| "the promoted copy has not finished its recovery".to_owned())?
        .map_err(|e| e.to_string())?;
    // A promoted primary grows its mapping only as the cluster's does, as
    // any primary opened here.
    let gate = stock.growth_gate(shard);
    held.with(|engine| engine.set_growth_gate(gate));
    held.lead(state, shard);
    Ok(Some(Resync {
        // ALLOC: the shard's id, once a promotion.
        shard: shard.clone(),
        // ALLOC: the copy's id, once a promotion.
        own: assigned.copy.allocation_id.clone(),
        term,
        starting,
        snapshot,
        carried: None,
        max_seen_auto_id_timestamp,
    }))
}

/// A batch's estimated bytes, as `Translog.Operation.estimateSize` counts
/// a document's source and id.
fn estimate(op: &LocalOp) -> usize {
    let body = match op {
        LocalOp::Index(i) => i.id.len().saturating_add(i.source.len()),
        LocalOp::Delete(d) => d.id.len(),
        LocalOp::NoOp(n) => n.reason.len(),
    };
    body.saturating_add(64)
}

impl Resync {
    /// Sends every batch to the group's other copies; stops when the
    /// primary is closed or no longer leads at the promotion's term, or a
    /// report the manager does not take.
    pub(super) fn run(mut self, stock: &StockShards) {
        let shard = self.shard.clone();
        let mut first = true;
        let mut sent = 0usize;
        let outcome = loop {
            let (operations, done) = match self.batch() {
                Ok(batch) => batch,
                Err(e) => break Err(Stop::Failed(e)),
            };
            if operations.is_empty() && !first {
                break Ok(());
            }
            let trim_above_seq_no = if first {
                self.starting.saturating_sub(1)
            } else {
                UNASSIGNED_SEQ_NO
            };
            first = false;
            sent = sent.saturating_add(operations.len());
            let request = ResyncReplicationRequest {
                header: ReplicationHeader {
                    parent: TaskId::EMPTY,
                    target: Target::Full {
                        shard: Some(shard.clone()),
                        index: shard.index.name.clone(),
                    },
                    wait_for_active_shards: -2,
                    timeout: TimeValue::millis(DEFAULT_TIMEOUT_MS),
                    routed_version: 0,
                },
                refresh: RefreshPolicy::None,
                trim_above_seq_no,
                max_seen_auto_id_timestamp: self.max_seen_auto_id_timestamp,
                operations,
            };
            if let Err(stop) = self.send(stock, request) {
                break Err(stop);
            }
            if done {
                break Ok(());
            }
        };
        match outcome {
            Ok(()) => oss_obs::info!(
                "stock primary resync completed",
                index = shard.index.name.as_str(),
                shard = shard.id,
                operations = sent
            ),
            Err(Stop::Closed) => oss_obs::info!(
                "stock primary resync stopped: the copy no longer leads",
                index = shard.index.name.as_str(),
                shard = shard.id
            ),
            Err(Stop::Failed(why)) => {
                oss_obs::warn!(
                    "stock primary resync failed: failing the primary",
                    index = shard.index.name.as_str(),
                    shard = shard.id,
                    reason = why.as_str()
                );
                // ALLOC: one message a failed resync.
                let cause = refuse::illegal_state(format!(
                    "exception during primary-replica resync: {why}"
                ));
                let failing = (self.own.as_str(), None, Some(&cause));
                let report = Report {
                    action: RESYNC_REPLICA,
                    mark_as_stale: false,
                };
                if self.send_failure(stock, failing, report).is_err() {
                    oss_obs::warn!(
                        "stock primary resync failed and the manager did not fail the primary",
                        index = shard.index.name.as_str(),
                        shard = shard.id
                    );
                }
            }
        }
    }

    fn send_failure(
        &self,
        stock: &StockShards,
        failing: (
            &str,
            Option<&str>,
            Option<&oss_transport::exception::RemoteException>,
        ),
        report: Report,
    ) -> Result<(), oss_transport::exception::RemoteException> {
        stock.fail_copy((&self.shard, self.term), failing, report)
    }

    /// The next batch's operations, and whether the snapshot is spent: up
    /// to `CHUNK_BYTES`, and at least one, so a batch is never far past it.
    fn batch(&mut self) -> Result<(Vec<oss_stock_wire::replication::Operation>, bool), String> {
        let Some(snapshot) = self.snapshot.as_mut() else {
            return Ok((Vec::new(), true));
        };
        // ALLOC: one batch of operations, about CHUNK_BYTES.
        let mut operations = Vec::new();
        let mut size = 0usize;
        loop {
            let next = match self.carried.take() {
                Some(op) => Some(op),
                None => snapshot.next().map_err(|e| e.to_string())?,
            };
            let Some(op) = next else {
                return Ok((operations, true));
            };
            let bytes = estimate(&op);
            if !operations.is_empty() && size.saturating_add(bytes) > CHUNK_BYTES {
                self.carried = Some(op);
                return Ok((operations, false));
            }
            size = size.saturating_add(bytes);
            operations.push(wire(op));
        }
    }

    /// Sends one batch to every copy the primary's group tracks, marking
    /// unavailable in-sync copies stale first, as a write does.
    fn send(&self, stock: &StockShards, request: ResyncReplicationRequest) -> Result<(), Stop> {
        let state = stock.recoveries.committed.get();
        let plan = stock
            .plan(&self.shard, state.as_deref())
            .filter(|plan| plan.term == self.term && plan.own == self.own)
            .ok_or(Stop::Closed)?;
        let unreported = |e: oss_transport::exception::RemoteException| {
            Stop::Failed(
                e.message
                    .unwrap_or_else(|| "the manager did not take a report".to_owned()),
            )
        };
        let stale_report = Report {
            action: RESYNC_REPLICA,
            mark_as_stale: true,
        };
        for stale in plan.stale() {
            stock
                .fail_copy((&self.shard, plan.term), (stale, None, None), stale_report)
                .map_err(unreported)?;
        }
        let mut phase = Concrete {
            target_allocation_id: String::new(),
            primary_term: plan.term,
            replica: Some(ReplicaCheckpoints {
                global_checkpoint: plan.global_checkpoint,
                max_seq_no_of_updates_or_deletes: plan.max_seq_no,
            }),
            request,
        };
        // ALLOC: one batch a copy, each bounded as MAX_FRAME says.
        let mut bodies = Vec::with_capacity(plan.targets.len());
        for target in &plan.targets {
            phase.target_allocation_id.clone_from(&target.allocation_id);
            let mut body = Vec::new();
            phase
                .write(&mut Output::new(&mut body, MAX_FRAME), |r, out| {
                    r.write(out)
                })
                .map_err(|e| Stop::Failed(e.to_string()))?;
            bodies.push(body);
        }
        drop(phase);
        let answers = stock.send_all(
            (&self.shard, RESYNC_REPLICA, BATCH_DEADLINE),
            &plan.targets,
            &bodies,
        );
        drop(bodies);
        stock
            .settle((&self.shard, &plan), answers, Some(RESYNC_REPORT))
            .map(|_| ())
            .map_err(unreported)
    }
}

/// Resyncs waiting for a thread, and how many threads run them.
struct Queue {
    waiting: VecDeque<(Arc<StockShards>, Resync)>,
    running: usize,
}

/// The member's resyncs, run `RESYNC_THREADS` at a time.
static QUEUE: Mutex<Queue> = Mutex::new(Queue {
    waiting: VecDeque::new(),
    running: 0,
});

/// Runs `resync` on one of the member's resync threads, starting one when
/// fewer than `RESYNC_THREADS` run; on the caller's thread when none can
/// be started.
pub(super) fn run_later(stock: Arc<StockShards>, resync: Resync) {
    let mut queue = QUEUE.lock().unwrap_or_else(PoisonError::into_inner);
    // ALLOC: one entry a promotion, bounded by the copies held here.
    queue.waiting.push_back((stock, resync));
    if queue.running >= RESYNC_THREADS {
        return;
    }
    queue.running = queue.running.saturating_add(1);
    drop(queue);
    let spawned = std::thread::Builder::new()
        .name("stock-resync".to_owned())
        .spawn(drain);
    if spawned.is_err() {
        drain();
    }
}

/// Runs the waiting resyncs until none is left.
fn drain() {
    loop {
        let next = {
            let mut queue = QUEUE.lock().unwrap_or_else(PoisonError::into_inner);
            let next = queue.waiting.pop_front();
            if next.is_none() {
                queue.running = queue.running.saturating_sub(1);
            }
            next
        };
        let Some((stock, resync)) = next else {
            return;
        };
        resync.run(&stock);
    }
}
