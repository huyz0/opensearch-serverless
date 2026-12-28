//! What a shard needs beyond a serverless primary's path when another
//! engine keeps the sequence numbers (the stock engine, ADR 0218): a no-op
//! tombstone for a sequence number with no document, a new primary term on
//! promotion, and a commit whose checkpoints and ids that engine gives.

use super::{Refused, Shard};

/// The commit user data an engine with its own translog and checkpoint
/// tracker gives a commit, as `InternalEngine.commitIndexWriter` writes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitPoint {
    /// `local_checkpoint`: the processed checkpoint when the commit started.
    pub local_checkpoint: i64,
    /// `max_seq_no`: the highest sequence number the engine has seen.
    pub max_seq_no: i64,
    /// `translog_uuid`.
    pub translog_uuid: String,
    /// `history_uuid`.
    pub history_uuid: String,
    /// `min_retained_seq_no`: the lowest sequence number soft deletes keep.
    pub min_retained_seq_no: i64,
    /// `max_unsafe_auto_id_timestamp`.
    pub max_unsafe_auto_id_timestamp: i64,
}

impl Shard<'_> {
    /// Writes the no-op tombstone for `seq_no` under `primary_term`
    /// (`InternalEngine.innerNoOp`). Whether the sequence number was
    /// processed before is the caller's check: its tracker knows.
    ///
    /// # Errors
    ///
    /// The engine refusing the document.
    pub fn no_op(&mut self, seq_no: i64, primary_term: i64, reason: &str) -> Result<(), Refused> {
        let tombstone = self
            .indexer
            .noop_tombstone(&mut self.writer, seq_no, primary_term, reason)
            .map_err(Refused::Mapping)?;
        self.before_native_block(std::slice::from_ref(&tombstone), &[])
            .map_err(Refused::Mapping)?;
        self.enter_partition(None, false)?;
        // ALLOC: one tombstone a no-op.
        self.writer
            .add_explicit_documents(vec![tombstone])
            .map_err(|e| Self::engine(&e))?;
        self.max_seq_no = self.max_seq_no.max(seq_no);
        self.last_write_millis = (self.clock)();
        Ok(())
    }

    /// The commit user data every later commit takes, a refresh inside a
    /// realtime get or a count included; `None` returns to a primary's own
    /// numbering.
    pub fn set_commit_point(&mut self, point: Option<CommitPoint>) {
        self.commit_point = point;
    }

    /// The primary term new writes take, raised on a promotion.
    pub fn set_primary_term(&mut self, primary_term: i64) {
        self.primary_term = primary_term;
    }

    /// The primary term new writes take.
    #[must_use]
    pub fn primary_term(&self) -> i64 {
        self.primary_term
    }
}
