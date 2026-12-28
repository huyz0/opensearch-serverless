//! The operation step of [`RecoverySource`]: the translog from the
//! starting sequence number to the highest one sampled, in batches, checked
//! against the range it must cover.

use super::{RecoverySource, Stage};
use crate::engine::{EngineError, LocalShard};
use crate::recovery::messages::OpsBatch;
use crate::seqno::LocalCheckpointTracker;
use crate::translog::Operation;

impl RecoverySource {
    /// The operation step's start, once tracking of the target began: samples the
    /// highest sequence number (operations above it reach the target as
    /// live replication), opens the translog from the starting number,
    /// and gives back the commit; the history stays held to the end.
    ///
    /// # Errors
    ///
    /// Files not all sent, or the translog failing.
    pub fn start_phase2(&mut self, shard: &mut LocalShard<'_>) -> Result<(), EngineError> {
        if self.snapshot.is_some()
            || !matches!(self.stage, Stage::Files | Stage::Ops)
            || (self.stage == Stage::Files && !self.files_sent())
        {
            return Err(EngineError::Recovery(
                "operations before the files are sent".to_owned(),
            ));
        }
        self.ending_seq_no = shard.seq_no_stats().max_seq_no;
        // No update or delete is above the highest sequence number, so it is
        // a bound Java's append-only check on a replica stays safe with.
        self.max_seq_no_of_updates_or_deletes = self.ending_seq_no;
        self.max_seen_auto_id_timestamp = shard.max_unsafe_auto_id_timestamp();
        let from = self.starting_seq_no.max(0);
        self.required = Some(
            LocalCheckpointTracker::new(from.saturating_sub(1), from.saturating_sub(1))
                .map_err(EngineError::Recovery)?,
        );
        if from <= self.ending_seq_no {
            self.snapshot = Some(shard.translog_snapshot(from, self.ending_seq_no)?);
        } else {
            self.snapshot = None;
            self.snapshot_done = true;
        }
        // The history hold stays to the end: the snapshot's files must not
        // be deleted under it where open files cannot outlive a delete.
        self.release_commit(shard)?;
        self.stage = Stage::Ops;
        self.phase_started = true;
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
        if !self.phase_started {
            return Err(EngineError::Recovery(
                "operations before their step started".to_owned(),
            ));
        }
        if self.stage != Stage::Ops
            || (self.snapshot_done && self.batches_sent > 0)
            || self.batches_in_flight >= self.limits.max_concurrent_operations
        {
            return Ok(None);
        }
        let mut operations = Vec::new();
        let mut bytes = 0usize;
        while !self.snapshot_done {
            let next = match self.snapshot.as_mut() {
                Some(snapshot) => snapshot.next()?,
                None => None,
            };
            let Some(op) = next else {
                self.snapshot_done = true;
                break;
            };
            let seq_no = op.seq_no();
            if seq_no < self.starting_seq_no || seq_no > self.ending_seq_no {
                continue;
            }
            bytes = bytes.saturating_add(estimate_size(&op));
            if let Some(required) = self.required.as_mut() {
                required.mark_seq_no_as_processed(seq_no);
            }
            // ALLOC: one batch, closed once past the chunk size.
            operations.push(op);
            if bytes >= self.limits.chunk_size {
                break;
            }
        }
        if operations.is_empty() && self.snapshot_done && self.batches_sent > 0 {
            // The last batch closed on the size limit, or the rest was
            // outside the range: nothing more to send.
            if self.batches_in_flight == 0 {
                self.complete()?;
            }
            return Ok(None);
        }
        self.batches_sent = self.batches_sent.saturating_add(1);
        self.sent_ops = self
            .sent_ops
            .saturating_add(i32::try_from(operations.len()).unwrap_or(i32::MAX));
        self.batches_in_flight = self.batches_in_flight.saturating_add(1);
        Ok(Some(OpsBatch {
            operations,
            total_operations: self.total_translog_ops,
            max_seen_auto_id_timestamp: self.max_seen_auto_id_timestamp,
            max_seq_no_of_updates_or_deletes: self.max_seq_no_of_updates_or_deletes,
        }))
    }

    /// Every operation sent and acknowledged: checked against the range the
    /// step must cover (`requiredOpsTracker`), then done.
    fn complete(&mut self) -> Result<(), EngineError> {
        let covered = self.required.as_ref().map_or(
            crate::seqno::NO_OPS_PERFORMED,
            LocalCheckpointTracker::processed_checkpoint,
        );
        if covered < self.ending_seq_no {
            return Err(EngineError::Recovery(format!(
                "translog replay failed to cover required sequence numbers (required range [{}:{}). first missing op is [{}])",
                self.starting_seq_no,
                self.ending_seq_no,
                covered.saturating_add(1)
            )));
        }
        self.stage = Stage::Sent;
        Ok(())
    }

    /// A batch acknowledged with the target's local checkpoint.
    ///
    /// # Errors
    ///
    /// The last batch acknowledged and a sequence number of the range never
    /// sent: the translog missed history it should hold.
    pub fn ops_done(&mut self, target_local_checkpoint: i64) -> Result<(), EngineError> {
        self.batches_in_flight = self.batches_in_flight.saturating_sub(1);
        self.target_local_checkpoint = self.target_local_checkpoint.max(target_local_checkpoint);
        if self.snapshot_done && self.batches_in_flight == 0 && self.stage == Stage::Ops {
            self.complete()?;
        }
        Ok(())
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
