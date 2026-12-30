//! What a shard's upkeep asks of its engine between requests, as Java's
//! `IndexShard.afterWriteOperation` and `flushOnIdle` do: whether the
//! translog grew enough since the last flush to flush again, or its open
//! generation enough to roll it.

use super::{EngineError, LocalShard};

impl LocalShard<'_> {
    /// `InternalEngine.shouldPeriodicallyFlush`: the translog since the
    /// last flush's commit holds at least `threshold` bytes, and a flush
    /// now would leave less of it behind (a commit in a newer generation,
    /// or every operation processed), so a flush does not follow a flush.
    pub fn should_periodically_flush(&self, threshold: u64) -> bool {
        if self.failed.is_some() {
            return false;
        }
        let of_last_commit = self
            .translog
            .min_generation_for_seq_no(self.flushed_local_checkpoint.saturating_add(1));
        if self.translog.size_in_bytes_by_min_gen(of_last_commit) < threshold {
            return false;
        }
        let processed = self.tracker.processed_checkpoint();
        let of_new_commit = self
            .translog
            .min_generation_for_seq_no(processed.saturating_add(1));
        of_last_commit < of_new_commit || processed == self.tracker.max_seq_no()
    }

    /// `Translog.shouldRollGeneration`: the open generation holds more
    /// than `threshold` bytes.
    pub fn should_roll_translog_generation(&self, threshold: u64) -> bool {
        self.failed.is_none() && self.translog.current_size_in_bytes() > threshold
    }

    /// `InternalEngine.rollTranslogGeneration`: closes the open generation
    /// and drops the ones the deletion policy no longer needs.
    ///
    /// # Errors
    ///
    /// The translog failing, which fails the shard.
    pub fn roll_translog_generation(&mut self) -> Result<(), EngineError> {
        self.ensure_open()?;
        let rolled = self
            .translog
            .roll_generation()
            .and_then(|()| self.translog.trim_unreferenced_readers());
        rolled.map_err(|e| self.fail(e.into()))
    }
}
