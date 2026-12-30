//! A stock primary as the source of a replica's peer recovery (Java's
//! `RecoverySourceHandler`): `start_recovery` is answered once the copy
//! holds the files and operations and is in sync. The primary's lock is
//! held for each step, never across a call to the target, so writes go on;
//! the copy is tracked before the operations, so every later write is sent
//! to it as a replica phase.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oss_stock_engine::recovery::{
    OpsBatch, RecoverySource, SourceLimits, SourceResult, TargetLease, TargetStart,
};
use oss_stock_engine::translog::Operation as LocalOp;
use oss_stock_wire::recovery::actions::{
    CLEAN_FILES, FILE_CHUNK, FILES_INFO, FINALIZE, HANDOFF_PRIMARY_CONTEXT, PREPARE_TRANSLOG,
    START_RECOVERY, TRANSLOG_OPS,
};
use oss_stock_wire::recovery::{
    CleanFilesRequest, FileChunkRequest, FilesInfoRequest, FinalizeRecoveryRequest,
    PrepareForTranslogRequest, RecoveryHeader, RecoveryResponse, StartRecoveryRequest,
    TranslogOperationsRequest, TranslogOperationsResponse,
};
use oss_stock_wire::replication::{DeleteOp, IndexOp, NoOp, Operation};
use oss_stock_wire::shard::ShardId;
use oss_transport::exception::{ExceptionKind, RemoteException};
use oss_transport::server::{Handler, Handlers, Request};
use oss_transport::stream::{Input, Output, TaskId};

use super::super::data_plane::recovery_refused;
use super::super::placement::is_marked;
use super::super::shard_actions::refuse;
use super::lease_state;
use super::shards::{StockShards, lock};
use super::slot::Slot;

/// `indices.recovery.internal_action_timeout`'s default: a step's answer.
const STEP_DEADLINE: Duration = Duration::from_secs(15 * 60);
/// `indices.recovery.internal_action_long_timeout`'s default: the clean
/// and finalize steps, which may commit and replay on the target.
const LONG_STEP_DEADLINE: Duration = Duration::from_secs(30 * 60);
/// How long a recovered copy may take to reach the global checkpoint
/// before it is in sync, its writes arriving as replica phases.
const IN_SYNC_DEADLINE: Duration = Duration::from_secs(30 * 60);
/// How often a copy catching up is looked at.
const IN_SYNC_TICK: Duration = Duration::from_millis(20);
/// The largest step written: a file chunk, an operation batch (closed past
/// the recovery's chunk size, so one operation over it: an operation came
/// in a frame the transport bounded) or the commit's file list.
const MAX_STEP: usize = oss_transport::server::DEFAULT_MAX_FRAME_BYTES;
/// `DelayRecoveryException`'s registry id: the target asks again once
/// the source's state lists the copy.
const DELAY_RECOVERY: i32 = 92;

/// An operation of the primary's translog as the wire carries it.
pub(super) fn wire(op: LocalOp) -> Operation {
    match op {
        LocalOp::Index(i) => Operation::Index(IndexOp {
            id: i.id,
            source: i.source,
            routing: i.routing,
            version: i.version,
            auto_generated_id_timestamp: i.auto_generated_id_timestamp,
            seq_no: i.seq_no,
            primary_term: i.primary_term,
        }),
        LocalOp::Delete(d) => Operation::Delete(DeleteOp {
            id: d.id,
            version: d.version,
            seq_no: d.seq_no,
            primary_term: d.primary_term,
            routing: d.routing,
        }),
        LocalOp::NoOp(n) => Operation::NoOp(NoOp {
            seq_no: n.seq_no,
            primary_term: n.primary_term,
            reason: n.reason,
        }),
    }
}

fn delayed(message: &str) -> RemoteException {
    RemoteException {
        kind: Some(ExceptionKind::OpenSearch(DELAY_RECOVERY)),
        // ALLOC: one message a delayed recovery.
        message: Some(message.to_owned()),
        complete: true,
        ..RemoteException::default()
    }
}

fn failed(e: impl std::fmt::Display) -> RemoteException {
    // ALLOC: one message a failed recovery.
    refuse::illegal_state(format!("the recovery failed on its source: {e}"))
}

/// One recovery sent from a primary held here: the target and the next
/// step's number.
struct Sending<'a> {
    shards: &'a StockShards,
    start: &'a StartRecoveryRequest,
    /// The primary's copy the recovery began on: a step finding another in
    /// its place stops.
    slot: Arc<Mutex<Slot>>,
    seq: i64,
    term: i64,
}

impl Sending<'_> {
    fn header(&mut self) -> RecoveryHeader {
        // Java numbers a recovery's requests from 0.
        let header = RecoveryHeader {
            parent: TaskId::EMPTY,
            request_seq_no: self.seq,
        };
        self.seq = self.seq.saturating_add(1);
        header
    }

    /// Sends one step to the target, answering its bytes.
    fn send(
        &self,
        action: &'static str,
        write: impl FnOnce(&mut Output<'_>) -> Result<(), oss_stock_wire::Error>,
        wait: Duration,
    ) -> Result<Vec<u8>, RemoteException> {
        self.live()?;
        // ALLOC: one step's bytes, bounded as MAX_STEP says.
        let mut body = Vec::new();
        write(&mut Output::new(&mut body, MAX_STEP)).map_err(|e| refuse::malformed(&e))?;
        let now = Instant::now();
        let deadline = now.checked_add(wait).unwrap_or(now);
        self.shards
            .recoveries
            .peers
            .call(&self.start.target_node, action, &body, deadline)
            .map_err(|e| match e {
                oss_transport::client::CallError::Remote(e) => e,
                other => failed(format!("the target did not answer {action}: {other:?}")),
            })
    }

    /// Runs `f` over the primary's directory, engine and group.
    fn at<T>(
        &self,
        f: impl FnOnce(
            &lucene_store::FsDirectory,
            &mut oss_stock_engine::engine::LocalShard<'_>,
            &mut super::primary_group::Group,
        ) -> T,
    ) -> Result<T, RemoteException> {
        let shard = &self.start.shard;
        let same = self
            .shards
            .slot(shard)
            .is_some_and(|now| Arc::ptr_eq(&now, &self.slot));
        if !same {
            return Err(failed("the primary's copy was closed"));
        }
        let mut held = lock(&self.slot);
        let answer = held.with_source(f);
        // A primary whose engine failed under a step is let go, reported.
        if let Some(why) = held.with(|s| s.failure().map(str::to_owned)).flatten() {
            self.shards.lose((shard, &self.slot), held, &why);
        }
        answer.ok_or_else(|| delayed("source shard is not an active primary"))
    }

    /// Stops unless the copy still recovers into the primary's group, on
    /// its node, in the newest state this member applied.
    fn live(&self) -> Result<(), RemoteException> {
        let state = self.shards.recoveries.committed.get();
        let (shard, start) = (&self.start.shard, self.start);
        let live = self.at(|_, _, group| {
            if let Some(state) = state.as_deref() {
                group.follow(state, shard);
            }
            group.recovering(&start.target_allocation_id, &start.target_node.id)
        })?;
        if live {
            Ok(())
        } else {
            Err(failed("the copy no longer recovers from this primary"))
        }
    }

    /// The files step, for a file-based recovery.
    fn files(&mut self, source: &mut RecoverySource) -> Result<(), RemoteException> {
        let Some(info) = source.files_info().cloned() else {
            return Ok(());
        };
        let (id, shard) = (self.start.recovery_id, &self.start.shard);
        let ops = source.total_translog_ops();
        let request = FilesInfoRequest {
            header: self.header(),
            recovery_id: id,
            shard: shard.clone(),
            file_names: info.names,
            file_sizes: info.sizes,
            existing_file_names: info.existing_names,
            existing_file_sizes: info.existing_sizes,
            total_translog_ops: ops,
        };
        self.send(FILES_INFO, |o| request.write(o), STEP_DEADLINE)?;
        while let Some(chunk) = self
            .at(|dir, engine, _| source.next_file_chunk(engine, dir))?
            .map_err(failed)?
        {
            let request = FileChunkRequest {
                header: self.header(),
                recovery_id: id,
                shard: shard.clone(),
                // ALLOC: the file's name, checksum and writer, once a chunk.
                name: chunk.md.name.clone(),
                position: i64::try_from(chunk.position).unwrap_or(i64::MAX),
                length: chunk.md.length,
                checksum: chunk.md.checksum.clone(),
                content: chunk.content,
                written_by: chunk.md.written_by.clone(),
                last_chunk: chunk.last,
                total_translog_ops: ops,
                source_throttle_nanos: 0,
            };
            self.send(FILE_CHUNK, |o| request.write(o), STEP_DEADLINE)?;
            source.file_chunk_done();
        }
        let global_checkpoint = self.at(|_, engine, _| engine.seq_no_stats().global_checkpoint)?;
        let snapshot = source
            .source_metadata()
            .cloned()
            .ok_or_else(|| failed("a file-based recovery with no commit"))?;
        let request = CleanFilesRequest {
            header: self.header(),
            recovery_id: id,
            shard: shard.clone(),
            snapshot,
            total_translog_ops: ops,
            global_checkpoint,
        };
        self.send(CLEAN_FILES, |o| request.write(o), LONG_STEP_DEADLINE)?;
        Ok(())
    }

    /// The operations step: the target tracked, then every operation from
    /// its start up to the highest sampled.
    fn operations(&mut self, source: &mut RecoverySource) -> Result<(), RemoteException> {
        let (id, shard) = (self.start.recovery_id, &self.start.shard);
        let request = PrepareForTranslogRequest {
            header: self.header(),
            recovery_id: id,
            shard: shard.clone(),
            total_translog_ops: source.total_translog_ops(),
        };
        self.send(PREPARE_TRANSLOG, |o| request.write(o), LONG_STEP_DEADLINE)?;
        let target = &self.start.target_allocation_id;
        let leases = self
            .at(|_, engine, group| {
                group.initiate_tracking(target)?;
                source.start_phase2(engine).map_err(|e| e.to_string())?;
                Ok::<_, String>(lease_state::set_to_wire(group.leases()))
            })?
            .map_err(failed)?;
        // The mapping the operations were written under, or a newer one: a
        // target behind it waits for the state that brings it.
        let mapping_version = self
            .shards
            .recoveries
            .committed
            .get()
            .and_then(|s| {
                s.metadata
                    .indices
                    .get(&shard.index.name)
                    .map(|m| m.mapping_version)
            })
            .unwrap_or(0);
        while let Some(batch) = source.next_ops().map_err(failed)? {
            let OpsBatch {
                operations,
                total_operations,
                max_seen_auto_id_timestamp,
                max_seq_no_of_updates_or_deletes,
            } = batch;
            let request = TranslogOperationsRequest {
                header: self.header(),
                recovery_id: id,
                shard: shard.clone(),
                // ALLOC: one batch, bounded by the recovery's chunk size.
                operations: operations.into_iter().map(wire).collect(),
                total_translog_ops: total_operations,
                max_seen_auto_id_timestamp,
                max_seq_no_of_updates_or_deletes,
                // ALLOC: the leases held as the operations started, a batch.
                retention_leases: leases.clone(),
                mapping_version,
            };
            let answer = self.send(TRANSLOG_OPS, |o| request.write(o), STEP_DEADLINE)?;
            let answered = TranslogOperationsResponse::read(&mut Input::new(&answer))
                .map_err(|e| refuse::malformed(&e))?;
            source.ops_done(answered.local_checkpoint).map_err(failed)?;
        }
        Ok(())
    }

    /// The copy marked in sync once it reached the global checkpoint, then
    /// the finalize step.
    fn finalize(&mut self, source: &RecoverySource) -> Result<(), RemoteException> {
        if !source.ops_sent() {
            return Err(failed("finalized before every operation was acknowledged"));
        }
        let target = &self.start.target_allocation_id;
        let reached = source.target_local_checkpoint();
        let mut done = self
            .at(|_, _, group| group.mark_in_sync(target, reached))?
            .map_err(failed)?;
        let now = Instant::now();
        let by = now.checked_add(IN_SYNC_DEADLINE).unwrap_or(now);
        while !done {
            if Instant::now() >= by {
                self.at(|_, _, group| group.cancel_in_sync(target))?;
                return Err(failed("the copy did not reach the global checkpoint"));
            }
            std::thread::sleep(IN_SYNC_TICK);
            if let Err(e) = self.live() {
                self.at(|_, _, group| group.cancel_in_sync(target))?;
                return Err(e);
            }
            done = self
                .at(|_, _, group| group.in_sync(target))?
                .ok_or_else(|| failed("the copy left the replication group"))?;
        }
        let global_checkpoint = self.at(|_, engine, _| engine.seq_no_stats().global_checkpoint)?;
        let request = FinalizeRecoveryRequest {
            header: self.header(),
            recovery_id: self.start.recovery_id,
            shard: self.start.shard.clone(),
            global_checkpoint,
            trim_above_seq_no: source.trim_above_seq_no(),
        };
        self.send(FINALIZE, |o| request.write(o), LONG_STEP_DEADLINE)?;
        Ok(())
    }
}

impl StockShards {
    /// Recovers the copy `start` names from the primary held here.
    ///
    /// # Errors
    ///
    /// The shard not held here as the primary, the copy not recovering in
    /// the state this member applied (a delay the target asks again
    /// after), or a step failing; the recovery then gives back what it
    /// held.
    pub(super) fn recover_from_here(
        &self,
        start: &StartRecoveryRequest,
    ) -> Result<RecoveryResponse, RemoteException> {
        let shard: &ShardId = &start.shard;
        let state = self.recoveries.committed.get();
        let Some(slot) = self.slot(shard) else {
            let marked = state
                .as_deref()
                .and_then(|s| s.metadata.indices.get(&shard.index.name))
                .is_some_and(|index| is_marked(&index.settings));
            return Err(if marked {
                recovery_refused()
            } else {
                refuse::not_held(shard)
            });
        };
        let mut sending = Sending {
            shards: self,
            start,
            slot,
            seq: 0,
            term: 0,
        };
        let target = start.target_allocation_id.as_str();
        let (mut source, term) = sending
            .at(|dir, engine, group| {
                if let Some(state) = state.as_deref() {
                    group.follow(state, shard);
                }
                if !group.is_primary_mode() {
                    // ALLOC: one message a refused recovery.
                    return Err(failed("the copy relocated and is no longer the primary"));
                }
                if !group.recovering(target, &start.target_node.id) {
                    return Err(delayed(
                        "source node does not have the shard listed in its state as allocated on the node",
                    ));
                }
                if !group.begin_source(target) {
                    return Err(delayed(
                        "recovery with same target already registered, waiting for previous recovery attempt to be cancelled or completed",
                    ));
                }
                let begun = RecoverySource::start(
                    engine,
                    dir,
                    TargetStart {
                        metadata: &start.metadata,
                        starting_seq_no: start.starting_seq_no,
                    },
                    TargetLease::NotUsed,
                    SourceLimits::default(),
                );
                match begun {
                    Ok(begun) => Ok((begun, engine.shard().primary_term())),
                    Err(e) => {
                        group.end_source(target);
                        Err(failed(e))
                    }
                }
            })
            .unwrap_or_else(Err)?;
        sending.term = term;
        let sent = sending.send_all(&mut source);
        let answer = match sent {
            Ok(files) => sending
                .at(|_, engine, _| source.finish(engine))
                .and_then(|done| done.map_err(failed))
                .map(|result| answer(&result, files)),
            Err(e) => {
                // A copy closed in the meantime holds nothing any more.
                let _ = sending.at(|_, engine, _| source.cancel(engine));
                Err(e)
            }
        };
        let _ = sending.at(|_, _, group| group.end_source(target));
        answer
    }
}

impl Sending<'_> {
    /// Every step after the start: the time the files took, and the whole.
    fn send_all(
        &mut self,
        source: &mut RecoverySource,
    ) -> Result<(Duration, Duration), RemoteException> {
        let began = Instant::now();
        self.files(source)?;
        let files = began.elapsed();
        self.operations(source)?;
        self.finalize(source)?;
        if self.start.primary_relocation {
            // `RecoverySourceHandler.finalizeRecovery`: the context is
            // handed off before the start request is answered.
            let (shards, slot) = (self.shards, Arc::clone(&self.slot));
            let routing = super::relocation_source::write_routing(&self.start.shard);
            shards.hand_off(&slot, self.start, |request| {
                let write = |o: &mut Output<'_>| request.write(o, &routing);
                self.send(HANDOFF_PRIMARY_CONTEXT, write, STEP_DEADLINE)
                    .map(drop)
            })?;
        }
        Ok((files, began.elapsed()))
    }
}

/// The start request's answer: what the recovery sent, and how long its
/// files and its operations took.
fn answer(result: &SourceResult, (files, all): (Duration, Duration)) -> RecoveryResponse {
    let millis = |d: Duration| i64::try_from(d.as_millis()).unwrap_or(i64::MAX);
    RecoveryResponse {
        // ALLOC: the file lists, once a recovery.
        phase1_file_names: result.files.names.clone(),
        phase1_file_sizes: result.files.sizes.clone(),
        phase1_existing_file_names: result.files.existing_names.clone(),
        phase1_existing_file_sizes: result.files.existing_sizes.clone(),
        phase1_total_size: result.total_size,
        phase1_existing_total_size: result.existing_total_size,
        phase1_time_millis: millis(files),
        phase1_throttling_wait_millis: 0,
        start_time_millis: 0,
        phase2_operations: result.sent_operations,
        phase2_time_millis: millis(all.saturating_sub(files)),
    }
}

/// Answers `start_recovery` for the stock primaries held here.
struct Source(Arc<StockShards>);

impl Handler for Source {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let start = StartRecoveryRequest::read(&mut Input::new(request.message))
            .map_err(|e| refuse::malformed(&e))?;
        let answer = self.0.recover_from_here(&start)?;
        answer.write(out).map_err(|e| refuse::malformed(&e))
    }
}

/// Answers `start_recovery` from the stock primaries `stock` holds, in
/// place of the data plane's refusal.
pub(crate) fn add(handlers: &mut Handlers, stock: &Arc<StockShards>) {
    handlers.insert(
        START_RECOVERY.to_owned(),
        Arc::new(Source(Arc::clone(stock))),
    );
}
