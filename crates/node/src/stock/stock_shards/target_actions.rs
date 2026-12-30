//! The requests a primary sends the copy it recovers, as
//! `PeerRecoveryTargetService`'s handlers take them at 3.10.0: the files it
//! sends and those the copy keeps (`filesInfo`), their chunks, the commit
//! to keep (`clean_files`), opening the engine (`prepare_translog`), the
//! operations past the commit (`translog_ops`) and the final global
//! checkpoint (`finalize`). Each is applied to the recovery under way on the
//! copy's slot, under its lock, and counts as the recovery's activity.
//!
//! A request naming a recovery that is not the one under way (an attempt
//! given up, a copy shut) is refused as a shard not held here, which fails
//! that attempt on the primary. A request the primary sends again after a
//! fault, with a request number already answered, gets its first answer,
//! a failure included, without being applied twice
//! (`RecoveryRequestTracker`). A relocating primary's context is taken
//! by `handoff`.

use std::sync::Arc;
use std::time::Instant;

use oss_stock_engine::engine::EngineError;
use oss_stock_engine::recovery::RecoveryTarget;
use oss_stock_engine::translog::{
    DeleteOp as LocalDelete, IndexOp as LocalIndex, NoOp as LocalNoOp, Operation as LocalOp,
};
use oss_stock_wire::gateway::store::StoreFileMetadata;
use oss_stock_wire::recovery::actions::{
    CLEAN_FILES, FILE_CHUNK, FILES_INFO, FINALIZE, PREPARE_TRANSLOG, TRANSLOG_OPS,
};
use oss_stock_wire::recovery::{
    CleanFilesRequest, FileChunkRequest, FilesInfoRequest, FinalizeRecoveryRequest,
    PrepareForTranslogRequest, RecoveryHeader, TranslogOperationsRequest,
    TranslogOperationsResponse,
};
use oss_stock_wire::replication::Operation;
use oss_stock_wire::shard::ShardId;
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Handlers, Request};
use oss_transport::stream::{Input, Output};

use super::super::shard_actions::refuse;
use super::lease_state;
use super::shards::{StockShards, lock};
use super::slot::Slot;

/// One decoded request: its recovery, shard, number, and what it asks.
struct Asked {
    recovery_id: i64,
    shard: ShardId,
    header: RecoveryHeader,
    step: Step,
}

/// What a request asks of the recovery.
enum Step {
    FilesInfo,
    Chunk(StoreFileMetadata, u64, Vec<u8>, bool),
    Clean(Box<oss_stock_wire::gateway::MetadataSnapshot>, i64),
    Prepare,
    Ops(
        Vec<LocalOp>,
        i64,
        oss_stock_wire::replication::RetentionLeases,
    ),
    Finalize(i64, i64),
}

/// The handler of one target action.
struct Target {
    shards: Arc<StockShards>,
    action: &'static str,
}

/// Adds the target actions, answered from `shards`' recoveries.
pub(crate) fn add(handlers: &mut Handlers, shards: &Arc<StockShards>) {
    for action in [
        FILES_INFO,
        FILE_CHUNK,
        CLEAN_FILES,
        PREPARE_TRANSLOG,
        TRANSLOG_OPS,
        FINALIZE,
    ] {
        handlers.insert(
            action.to_owned(),
            Arc::new(Target {
                shards: Arc::clone(shards),
                action,
            }),
        );
    }
    super::handoff::add(handlers, shards);
}

fn malformed(e: oss_stock_wire::Error) -> RemoteException {
    refuse::malformed(&e)
}

/// A translog operation as the local engine logs it.
pub(crate) fn local(op: Operation) -> LocalOp {
    match op {
        Operation::Index(i) => LocalOp::Index(LocalIndex {
            id: i.id,
            source: i.source,
            routing: i.routing,
            version: i.version,
            auto_generated_id_timestamp: i.auto_generated_id_timestamp,
            seq_no: i.seq_no,
            primary_term: i.primary_term,
        }),
        Operation::Delete(d) => LocalOp::Delete(LocalDelete {
            id: d.id,
            routing: d.routing,
            version: d.version,
            seq_no: d.seq_no,
            primary_term: d.primary_term,
        }),
        Operation::NoOp(n) => LocalOp::NoOp(LocalNoOp {
            seq_no: n.seq_no,
            primary_term: n.primary_term,
            reason: n.reason,
        }),
    }
}

/// Decodes a request of `action`.
fn read(action: &str, message: &[u8]) -> Result<Asked, RemoteException> {
    let mut input = Input::new(message);
    let input = &mut input;
    Ok(match action {
        FILES_INFO => {
            let r = FilesInfoRequest::read(input).map_err(malformed)?;
            Asked {
                recovery_id: r.recovery_id,
                shard: r.shard,
                header: r.header,
                step: Step::FilesInfo,
            }
        }
        FILE_CHUNK => {
            let r = FileChunkRequest::read(input).map_err(malformed)?;
            let position = u64::try_from(r.position).map_err(|_| {
                // ALLOC: one message a refused request.
                refuse::unsupported(format!("a chunk at position {}", r.position))
            })?;
            let md = StoreFileMetadata {
                name: r.name,
                length: r.length,
                checksum: r.checksum,
                written_by: r.written_by,
                hash: Vec::new(),
            };
            Asked {
                recovery_id: r.recovery_id,
                shard: r.shard,
                header: r.header,
                step: Step::Chunk(md, position, r.content, r.last_chunk),
            }
        }
        CLEAN_FILES => {
            let r = CleanFilesRequest::read(input).map_err(malformed)?;
            Asked {
                recovery_id: r.recovery_id,
                shard: r.shard,
                header: r.header,
                step: Step::Clean(Box::new(r.snapshot), r.global_checkpoint),
            }
        }
        PREPARE_TRANSLOG => {
            let r = PrepareForTranslogRequest::read(input).map_err(malformed)?;
            Asked {
                recovery_id: r.recovery_id,
                shard: r.shard,
                header: r.header,
                step: Step::Prepare,
            }
        }
        TRANSLOG_OPS => {
            let r = TranslogOperationsRequest::read(input).map_err(malformed)?;
            // ALLOC: the request's operations, already decoded.
            let ops = r.operations.into_iter().map(local).collect();
            Asked {
                recovery_id: r.recovery_id,
                shard: r.shard,
                header: r.header,
                step: Step::Ops(ops, r.max_seen_auto_id_timestamp, r.retention_leases),
            }
        }
        _ => {
            let r = FinalizeRecoveryRequest::read(input).map_err(malformed)?;
            Asked {
                recovery_id: r.recovery_id,
                shard: r.shard,
                header: r.header,
                step: Step::Finalize(r.global_checkpoint, r.trim_above_seq_no),
            }
        }
    })
}

/// Applies `step` to the recovery; answers the local checkpoint for
/// operations.
fn apply(target: &mut RecoveryTarget<'_>, step: Step) -> Result<Option<i64>, EngineError> {
    match step {
        Step::FilesInfo => target.files_info().map(|()| None),
        Step::Chunk(md, position, content, last) => target
            .file_chunk(&md, position, content, last)
            .map(|()| None),
        Step::Clean(snapshot, gcp) => target.clean_files(&snapshot, gcp).map(|()| None),
        Step::Prepare => target.prepare_for_translog().map(|()| None),
        Step::Ops(ops, max_seen, _) => target.index_translog_ops(&ops, max_seen).map(Some),
        Step::Finalize(gcp, trim) => target.finalize(gcp, trim).map(|()| None),
    }
}

/// Before a step: the leases the directory persisted, taken as the engine
/// opens for the operations (`innerOpenEngineAndTranslog` loads them), and
/// the leases an operation batch carries, taken before its operations
/// (`updateRetentionLeasesOnReplica`). A lease file that does not read
/// fails the step, as Java's.
fn leases_before(held: &mut Slot, step: &mut Step, shard: &ShardId) -> Result<(), RemoteException> {
    let refused = |why: String| refuse::on(refuse::illegal_state(why), shard);
    match step {
        Step::Prepare => {
            let loaded = lease_state::read(held.dir())
                // ALLOC: one message a lease file that does not read.
                .map_err(|e| refused(format!("the retention leases did not load: {e}")))?;
            if let Some(loaded) = loaded {
                held.leases.take(loaded);
            }
        }
        Step::Ops(_, _, leases) => held
            .leases
            .take(lease_state::from_wire(leases).map_err(refused)?),
        _ => {}
    }
    Ok(())
}

/// After a step: the files cleaned, the copy's new, empty set written over
/// whatever the directory held (a file-based recovery's copy is a new one,
/// `cleanFiles`); the recovery finalized, its leases persisted
/// (`finalizeRecovery`, which persists before trimming the translog; here
/// after, a failure failing the recovery either way).
fn leases_after(held: &mut Slot, action: &str, shard: &ShardId) -> Result<(), RemoteException> {
    match action {
        CLEAN_FILES => {
            held.leases = lease_state::Leases::default();
            lease_state::persist(held, shard)
        }
        FINALIZE => lease_state::persist(held, shard),
        _ => Ok(()),
    }
}

impl Handler for Target {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let mut asked = read(self.action, request.message)?;
        let shard = asked.shard.clone();
        let slot = self
            .shards
            .slot(&shard)
            .ok_or_else(|| refuse::not_held(&shard))?;
        let mut held = lock(&slot);
        let seq_no = asked.header.request_seq_no;
        let earlier = match held.job.as_mut() {
            Some(job) if job.recovery_id == asked.recovery_id => {
                job.active_at = Instant::now();
                job.answered(seq_no)
            }
            _ => return Err(refuse::not_held(&shard)),
        };
        let answer = match earlier {
            Some(answer) => answer,
            None => {
                let answer = leases_before(&mut held, &mut asked.step, &shard)
                    .and_then(|()| {
                        held.target(|t| apply(t, asked.step))
                            .ok_or_else(|| refuse::not_held(&shard))?
                            // ALLOC: one message a failed step.
                            .map_err(|e| refuse::on(refuse::illegal_state(e.to_string()), &shard))
                    })
                    .and_then(|checkpoint| {
                        leases_after(&mut held, self.action, &shard).map(|()| checkpoint)
                    });
                if let Some(job) = held.job.as_mut() {
                    // ALLOC: one answer kept a request (see `Job::answer`).
                    job.answer(seq_no, answer.clone());
                }
                answer
            }
        };
        drop(held);
        let checkpoint = answer?;
        if self.action == TRANSLOG_OPS {
            // A request answered before and let go is answered again from the
            // engine.
            let local_checkpoint = match checkpoint {
                Some(checkpoint) => checkpoint,
                None => lock(&slot)
                    .with_replica(|s| s.seq_no_stats().local_checkpoint)
                    .ok_or_else(|| refuse::not_held(&shard))?,
            };
            TranslogOperationsResponse { local_checkpoint }
                .write(out)
                .map_err(|e| refuse::malformed(&e))?;
        }
        Ok(())
    }
}
