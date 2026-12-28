//! The primary's half of a peer recovery, ported from
//! `indices/recovery/RecoverySourceHandler.java` and
//! `LocalStorePeerRecoverySourceHandler.java` at 3.10.0.
//!
//! [`RecoverySource::start`] decides between a sequence-number based
//! recovery (the target's history is this shard's and the translog holds
//! every operation from the target's start) and a file-based one from the
//! safe commit, which it holds. The caller then moves the messages, in
//! Java's order:
//!
//! 1. file based only: [`RecoverySource::files_info`], every chunk
//!    [`RecoverySource::next_file_chunk`] gives (at most the limit in flight,
//!    each acknowledged with [`RecoverySource::file_chunk_done`]), the
//!    retention lease on the caller's tracker, then `clean_files` with
//!    [`RecoverySource::source_metadata`] and the last known global
//!    checkpoint;
//! 2. `prepare_translog` with [`RecoverySource::total_translog_ops`];
//! 3. tracking of the target started on the caller's tracker, then
//!    [`RecoverySource::start_phase2`], which samples the highest sequence
//!    number, and every batch [`RecoverySource::next_ops`] gives, each
//!    acknowledged with the target's local checkpoint
//!    ([`RecoverySource::ops_done`]);
//! 4. the target marked in sync at that checkpoint, then `finalize` with the
//!    global checkpoint and [`RecoverySource::trim_above_seq_no`];
//! 5. [`RecoverySource::finish`], or [`RecoverySource::cancel`] at any
//!    point, which gives back what the recovery held.

use lucene_store::Directory;
use lucene_store::directory::Input;
use oss_stock_wire::gateway::store::{MetadataSnapshot, StoreFileMetadata};

use super::messages::{
    FileChunk, FilesInfo, OpsBatch, SourceLimits, SourceResult, TargetLease, TargetStart,
};
use super::metadata::{metadata_of, recovery_diff};
use crate::engine::{EngineError, HeldCommit, LocalShard};
use crate::seqno::UNASSIGNED_SEQ_NO;
use crate::translog::{Operation, Snapshot};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Files,
    Ops,
    Sent,
}

/// The primary's side of one peer recovery.
pub struct RecoverySource {
    starting_seq_no: i64,
    commit: Option<HeldCommit>,
    history: Option<i64>,
    source_metadata: Option<MetadataSnapshot>,
    info: FilesInfo,
    to_send: Vec<StoreFileMetadata>,
    total_size: i64,
    existing_total_size: i64,
    total_translog_ops: i32,
    limits: SourceLimits,
    stage: Stage,
    file: usize,
    position: u64,
    input: Option<Input>,
    chunks_in_flight: usize,
    ending_seq_no: i64,
    snapshot: Option<Snapshot>,
    snapshot_done: bool,
    max_seen_auto_id_timestamp: i64,
    batches_in_flight: usize,
    sent_ops: i32,
    target_local_checkpoint: i64,
}

impl std::fmt::Debug for RecoverySource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecoverySource")
            .field("starting_seq_no", &self.starting_seq_no)
            .field("commit", &self.commit)
            .field("stage", &self.stage)
            .field("file", &self.file)
            .field("sent_ops", &self.sent_ops)
            .finish_non_exhaustive()
    }
}

impl RecoverySource {
    /// `innerRecoveryToTarget`'s plan: sequence-number based when the
    /// target's history is `shard`'s, its start is assigned, the translog
    /// holds every operation from it and its lease (if leases are used)
    /// retains from it; else file based from the safe commit, held with the
    /// operations above it. A file-based start lists the files the target
    /// lacks or has different, by `recoveryDiff`.
    ///
    /// # Errors
    ///
    /// The shard failed, its safe commit's files not reading (corrupt files
    /// fail the shard), or the translog failing.
    pub fn start(
        shard: &mut LocalShard<'_>,
        dir: &dyn Directory,
        target: TargetStart<'_>,
        lease: TargetLease,
        limits: SourceLimits,
    ) -> Result<Self, EngineError> {
        if limits.chunk_size == 0
            || limits.max_concurrent_file_chunks == 0
            || limits.max_concurrent_operations == 0
        {
            return Err(EngineError::Recovery(format!(
                "limits must be positive: {limits:?}"
            )));
        }
        let mut source = Self {
            starting_seq_no: target.starting_seq_no,
            commit: None,
            history: None,
            source_metadata: None,
            info: FilesInfo::default(),
            to_send: Vec::new(),
            total_size: 0,
            existing_total_size: 0,
            total_translog_ops: 0,
            limits,
            stage: Stage::Files,
            file: 0,
            position: 0,
            input: None,
            chunks_in_flight: 0,
            ending_seq_no: UNASSIGNED_SEQ_NO,
            snapshot: None,
            snapshot_done: false,
            max_seen_auto_id_timestamp: -1,
            batches_in_flight: 0,
            sent_ops: 0,
            target_local_checkpoint: crate::seqno::NO_OPS_PERFORMED,
        };
        let same_history = target
            .metadata
            .commit_user_data
            .iter()
            .any(|(k, v)| k == oss_shard_engine::HISTORY_UUID_KEY && v == shard.history_uuid());
        let lease_retains = match lease {
            TargetLease::NotUsed => true,
            TargetLease::Missing => false,
            TargetLease::Retaining(from) => from <= target.starting_seq_no,
        };
        if target.starting_seq_no >= 0 && same_history && lease_retains {
            // Held before the check, so nothing checked is trimmed after.
            shard.acquire_history(target.starting_seq_no);
            source.history = Some(target.starting_seq_no);
            match shard.has_complete_history(target.starting_seq_no) {
                Ok(true) => {
                    source.total_translog_ops = count_ops(shard, target.starting_seq_no)?;
                    source.stage = Stage::Ops;
                    return Ok(source);
                }
                Ok(false) => source.release_history(shard),
                Err(e) => {
                    source.cancel(shard);
                    return Err(e);
                }
            }
        }
        if let Err(e) = source.plan_files(shard, dir, target.metadata) {
            source.cancel(shard);
            return Err(e);
        }
        Ok(source)
    }

    fn plan_files(
        &mut self,
        shard: &mut LocalShard<'_>,
        dir: &dyn Directory,
        target: &MetadataSnapshot,
    ) -> Result<(), EngineError> {
        let commit = shard.acquire_safe_commit()?;
        self.starting_seq_no = commit.local_checkpoint.saturating_add(1);
        shard.acquire_history(self.starting_seq_no);
        self.history = Some(self.starting_seq_no);
        let segments_file = commit.segments_file.clone();
        self.commit = Some(commit);
        let md = metadata_of(dir, &segments_file)?;
        let diff = recovery_diff(&md, target);
        for f in &diff.identical {
            self.info.existing_names.push(f.name.clone());
            self.info.existing_sizes.push(f.length);
            self.existing_total_size = self.existing_total_size.saturating_add(f.length);
            self.total_size = self.total_size.saturating_add(f.length);
        }
        for f in diff.different.iter().chain(&diff.missing) {
            self.info.names.push(f.name.clone());
            self.info.sizes.push(f.length);
            self.total_size = self.total_size.saturating_add(f.length);
        }
        self.to_send = diff.different.into_iter().chain(diff.missing).collect();
        self.source_metadata = Some(md);
        self.total_translog_ops = count_ops(shard, self.starting_seq_no)?;
        Ok(())
    }

    /// The sequence number the operation step starts from.
    pub fn starting_seq_no(&self) -> i64 {
        self.starting_seq_no
    }

    /// Whether the target keeps its files and gets operations only.
    pub fn is_seq_no_based(&self) -> bool {
        self.commit.is_none()
    }

    /// The `filesInfo` request's lists; `None` for a sequence-number based
    /// recovery.
    pub fn files_info(&self) -> Option<&FilesInfo> {
        self.source_metadata.as_ref().map(|_| &self.info)
    }

    /// The held commit's metadata, for `clean_files`; `None` for a
    /// sequence-number based recovery.
    pub fn source_metadata(&self) -> Option<&MetadataSnapshot> {
        self.source_metadata.as_ref()
    }

    /// The operations the operation step expects to send, for the requests that carry
    /// the count.
    pub fn total_translog_ops(&self) -> i32 {
        self.total_translog_ops
    }

    /// The next file chunk to send, or `None` when the in-flight limit is
    /// reached or every chunk is sent.
    ///
    /// # Errors
    ///
    /// A file of the held commit not reading.
    pub fn next_file_chunk(
        &mut self,
        dir: &dyn Directory,
    ) -> Result<Option<FileChunk>, EngineError> {
        if self.stage != Stage::Files
            || self.chunks_in_flight >= self.limits.max_concurrent_file_chunks
        {
            return Ok(None);
        }
        let Some(md) = self.to_send.get(self.file).cloned() else {
            return Ok(None);
        };
        if self.input.is_none() {
            self.input = Some(
                dir.open(&md.name)
                    .map_err(|e| EngineError::Engine(e.to_string()))?,
            );
        }
        let Some(input) = self.input.as_ref() else {
            return Ok(None);
        };
        let length = u64::try_from(md.length).unwrap_or(0);
        if input.len() as u64 != length {
            return Err(EngineError::Corrupted(format!(
                "[{}] is {} bytes, its commit says {length}",
                md.name,
                input.len()
            )));
        }
        let start = usize::try_from(self.position).unwrap_or(usize::MAX);
        let end = start
            .saturating_add(self.limits.chunk_size)
            .min(input.len());
        // ALLOC: one chunk, at most the chunk size.
        let content = input.get(start..end).unwrap_or_default().to_vec();
        let last = end >= input.len();
        let chunk = FileChunk {
            md,
            position: self.position,
            content,
            last,
        };
        self.chunks_in_flight = self.chunks_in_flight.saturating_add(1);
        if last {
            self.file = self.file.saturating_add(1);
            self.position = 0;
            self.input = None;
        } else {
            self.position = end as u64;
        }
        Ok(Some(chunk))
    }

    /// A file chunk acknowledged.
    pub fn file_chunk_done(&mut self) {
        self.chunks_in_flight = self.chunks_in_flight.saturating_sub(1);
    }

    /// Every file chunk sent and acknowledged.
    pub fn files_sent(&self) -> bool {
        self.file >= self.to_send.len() && self.chunks_in_flight == 0
    }

    /// The operation step's start, once tracking of the target began: samples the
    /// highest sequence number (operations above it reach the target as
    /// live replication), opens the translog from the starting number,
    /// and gives back the commit and the history hold (the snapshot keeps
    /// its files).
    ///
    /// # Errors
    ///
    /// Files not all sent, or the translog failing.
    pub fn start_phase2(&mut self, shard: &mut LocalShard<'_>) -> Result<(), EngineError> {
        if !matches!(self.stage, Stage::Files | Stage::Ops)
            || (self.stage == Stage::Files && !self.files_sent())
        {
            return Err(EngineError::Recovery(
                "operations before the files are sent".to_owned(),
            ));
        }
        self.ending_seq_no = shard.seq_no_stats().max_seq_no;
        self.max_seen_auto_id_timestamp = shard.max_unsafe_auto_id_timestamp();
        self.snapshot = Some(shard.translog_snapshot(self.starting_seq_no.max(0), i64::MAX)?);
        self.release_commit(shard)?;
        self.release_history(shard);
        self.stage = Stage::Ops;
        Ok(())
    }

    /// The next batch of operations, or `None` when the in-flight limit is
    /// reached or every operation is sent. A batch closes once its
    /// operations pass the chunk size.
    ///
    /// # Errors
    ///
    /// Before [`RecoverySource::start_phase2`], or the translog failing.
    pub fn next_ops(&mut self) -> Result<Option<OpsBatch>, EngineError> {
        if self.stage != Stage::Ops
            || self.snapshot_done
            || self.batches_in_flight >= self.limits.max_concurrent_operations
        {
            return Ok(None);
        }
        let Some(snapshot) = self.snapshot.as_mut() else {
            return Err(EngineError::Recovery(
                "operations before their step started".to_owned(),
            ));
        };
        let mut operations = Vec::new();
        let mut bytes = 0usize;
        loop {
            let Some(op) = snapshot.next()? else {
                self.snapshot_done = true;
                break;
            };
            let seq_no = op.seq_no();
            if seq_no < self.starting_seq_no || seq_no > self.ending_seq_no {
                continue;
            }
            bytes = bytes.saturating_add(estimate_size(&op));
            // ALLOC: one batch, closed once past the chunk size.
            operations.push(op);
            if bytes >= self.limits.chunk_size {
                break;
            }
        }
        if operations.is_empty() && self.snapshot_done && self.sent_ops > 0 {
            return Ok(None);
        }
        self.sent_ops = self
            .sent_ops
            .saturating_add(i32::try_from(operations.len()).unwrap_or(i32::MAX));
        self.batches_in_flight = self.batches_in_flight.saturating_add(1);
        Ok(Some(OpsBatch {
            operations,
            total_operations: self.total_translog_ops,
            max_seen_auto_id_timestamp: self.max_seen_auto_id_timestamp,
        }))
    }

    /// A batch acknowledged with the target's local checkpoint.
    pub fn ops_done(&mut self, target_local_checkpoint: i64) {
        self.batches_in_flight = self.batches_in_flight.saturating_sub(1);
        self.target_local_checkpoint = self.target_local_checkpoint.max(target_local_checkpoint);
        if self.snapshot_done && self.batches_in_flight == 0 {
            self.stage = Stage::Sent;
        }
    }

    /// Every operation sent and acknowledged: the target is ready to be
    /// marked in sync at [`RecoverySource::target_local_checkpoint`] and
    /// finalized.
    pub fn ops_sent(&self) -> bool {
        self.stage == Stage::Sent
    }

    /// The target's local checkpoint after the operation step.
    pub fn target_local_checkpoint(&self) -> i64 {
        self.target_local_checkpoint
    }

    /// `finalize`'s `trim_above_seq_no`: one below the starting number.
    pub fn trim_above_seq_no(&self) -> i64 {
        self.starting_seq_no.saturating_sub(1)
    }

    /// The recovery's answer, once `finalize` is acknowledged; gives back
    /// anything still held.
    ///
    /// # Errors
    ///
    /// Operations not all sent; the shard failing to release its commit.
    pub fn finish(mut self, shard: &mut LocalShard<'_>) -> Result<SourceResult, EngineError> {
        if self.stage != Stage::Sent {
            self.cancel(shard);
            return Err(EngineError::Recovery(
                "finished before every operation was sent".to_owned(),
            ));
        }
        self.release_commit(shard)?;
        self.release_history(shard);
        Ok(SourceResult {
            files: std::mem::take(&mut self.info),
            total_size: self.total_size,
            existing_total_size: self.existing_total_size,
            sent_operations: self.sent_ops,
        })
    }

    /// Stops the recovery and gives back what it held.
    pub fn cancel(mut self, shard: &mut LocalShard<'_>) {
        let _ = self.release_commit(shard);
        self.release_history(shard);
    }

    fn release_commit(&mut self, shard: &mut LocalShard<'_>) -> Result<(), EngineError> {
        match self.commit.take() {
            Some(commit) => shard.release_commit(&commit),
            None => Ok(()),
        }
    }

    fn release_history(&mut self, shard: &mut LocalShard<'_>) {
        if let Some(from) = self.history.take() {
            shard.release_history(from);
        }
    }
}

/// `countNumberOfHistoryOperations` over the translog: operations from
/// `from_seq_no` on, each sequence number once.
fn count_ops(shard: &mut LocalShard<'_>, from_seq_no: i64) -> Result<i32, EngineError> {
    let max = shard.seq_no_stats().max_seq_no;
    if from_seq_no > max {
        return Ok(0);
    }
    let mut snapshot = shard.translog_snapshot(from_seq_no.max(0), max)?;
    let mut count = 0i32;
    while snapshot.next()?.is_some() {
        count = count.saturating_add(1);
    }
    Ok(count)
}

/// `Translog.Operation.estimateSize`'s order: the operation's variable
/// parts plus a fixed header.
fn estimate_size(op: &Operation) -> usize {
    const HEADER: usize = 4 * 8 + 16;
    match op {
        Operation::Index(i) => HEADER
            .saturating_add(i.id.len().saturating_mul(2))
            .saturating_add(i.source.len())
            .saturating_add(i.routing.as_ref().map_or(0, |r| r.len().saturating_mul(2))),
        Operation::Delete(d) => HEADER.saturating_add(d.id.len().saturating_mul(2)),
        Operation::NoOp(n) => HEADER.saturating_add(n.reason.len().saturating_mul(2)),
    }
}
