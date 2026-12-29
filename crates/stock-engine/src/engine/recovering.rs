//! What a peer recovery target asks of its shard beyond writes: the
//! primary's auto-id timestamp, trimming the operations an earlier primary
//! wrote above the recovery's start, and whether the last commit holds
//! every operation (`IndexShard`'s `updateMaxUnsafeAutoIdTimestamp`,
//! `trimOperationOfPreviousPrimaryTerms`, and `RecoveryTarget`'s
//! `hasUncommittedOperations`).

use super::{EngineError, LocalShard, Replicated};
use crate::translog::Snapshot;

impl LocalShard<'_> {
    /// Raises the highest unsafe auto-generated id timestamp to the
    /// primary's.
    pub fn update_max_unsafe_auto_id_timestamp(&mut self, timestamp: i64) {
        self.max_unsafe_auto_id_timestamp = self.max_unsafe_auto_id_timestamp.max(timestamp);
    }

    /// Rolls the translog to a new generation and drops, from the
    /// generations of earlier terms, every operation above `above_seq_no`:
    /// those an earlier primary wrote and the new one's history does not
    /// hold.
    ///
    /// # Errors
    ///
    /// The translog failing, which fails the shard.
    pub fn trim_operations_of_previous_terms(
        &mut self,
        above_seq_no: i64,
    ) -> Result<(), EngineError> {
        self.ensure_open()?;
        let term = self.shard.primary_term();
        let trimmed = self
            .translog
            .roll_generation()
            .and_then(|()| self.translog.trim_operations(term, above_seq_no));
        trimmed.map_err(|e| self.fail(e.into()))
    }

    /// The highest unsafe auto-generated id timestamp: what a recovery
    /// source sends as the primary's (Java sends the highest seen, which is
    /// never below it; a replica here takes no append-only shortcut that the
    /// difference would matter to).
    pub fn max_unsafe_auto_id_timestamp(&self) -> i64 {
        self.max_unsafe_auto_id_timestamp
    }

    /// Replays every translog operation above the processed checkpoint into
    /// Lucene, as a copy promoted to primary does first
    /// (`restoreLocalHistoryFromTranslog`): a copy reset to its global
    /// checkpoint for a primary promoted elsewhere, which then failed before
    /// its resync finished, gets back the acknowledged writes the reset
    /// reverted. Answers how many were replayed. A replay commits Lucene
    /// after, which Java's restore does not; it holds the same operations.
    ///
    /// # Errors
    ///
    /// The translog not reading, or an operation not applying.
    pub fn restore_local_history_from_translog(&mut self) -> Result<u64, EngineError> {
        self.ensure_open()?;
        let processed = self.tracker.processed_checkpoint();
        self.recover_from_translog(processed, i64::MAX)
    }

    /// Fills every sequence number from above the processed checkpoint to
    /// the max with a no-op at `primary_term`, then syncs the translog, as
    /// a promoted primary does (`InternalEngine.fillSeqNoGaps`): the
    /// operations an old primary gave numbers to and this copy never got.
    /// Answers how many it filled.
    ///
    /// # Errors
    ///
    /// The no-op or the sync failing, which fails the shard.
    pub fn fill_seq_no_gaps(&mut self, primary_term: i64) -> Result<usize, EngineError> {
        self.ensure_open()?;
        let max = self.tracker.max_seq_no();
        let mut filled = 0usize;
        let mut seq_no = self.tracker.processed_checkpoint().saturating_add(1);
        while seq_no <= max {
            self.apply(&Replicated::NoOp {
                seq_no,
                primary_term,
                reason: "filling gaps",
            })?;
            filled = filled.saturating_add(1);
            seq_no = self.tracker.processed_checkpoint().saturating_add(1);
        }
        self.sync()?;
        Ok(filled)
    }

    /// Operations processed above the last flush's local checkpoint.
    pub fn has_uncommitted_operations(&self) -> bool {
        self.tracker.max_seq_no() > self.flushed_local_checkpoint
    }

    /// The operations from `from_seq_no` to `to_seq_no` the translog holds,
    /// in its order (`newChangesSnapshot` over the translog): what a
    /// recovery source sends after the files.
    ///
    /// # Errors
    ///
    /// The translog failing, which fails the shard.
    pub fn translog_snapshot(
        &mut self,
        from_seq_no: i64,
        to_seq_no: i64,
    ) -> Result<Snapshot, EngineError> {
        self.ensure_open()?;
        let snapshot = self.translog.snapshot(from_seq_no, to_seq_no, false);
        snapshot.map_err(|e| self.fail(e.into()))
    }

    /// Fails the shard when `error` says its files are corrupt (a recovery
    /// source read them, `failShard` on a `CorruptIndexException`); answers
    /// `error` either way.
    pub fn fail_if_corrupted(&mut self, error: EngineError) -> EngineError {
        if matches!(error, EngineError::Corrupted(_)) {
            self.fail(error)
        } else {
            error
        }
    }
}
