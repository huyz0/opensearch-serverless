//! Segment flushes built without holding the shard ([`oss_shard_engine`]'s
//! taken flushes): the caller takes the buffered documents holding the
//! shard, builds them with [`build_flush`] after letting it go, and hands
//! the result back. Until then nothing may commit: the caller keeps
//! refreshes, flushes and recoveries away from the shard meanwhile.
//!
//! Merges are taken the same way, after a refresh, but anything may use the
//! shard while one runs: its publish only replaces segments, and the next
//! refresh commits it.

pub use oss_shard_engine::{
    BuiltFlush, FailedFlush, RanShardMerge, ShardMerge, TakenFlush, build_flush,
};

use super::{EngineError, LocalShard};

impl LocalShard<'_> {
    /// Defers the writer's automatic flush while `on`, so a caller can take
    /// it ([`Self::take_flush`]).
    pub fn defer_flush(&mut self, on: bool) {
        self.shard.defer_flush(on);
    }

    /// The documents of a flush the writer deferred, to build without the
    /// shard; `None` when none is due or one is already in flight.
    ///
    /// # Errors
    ///
    /// The writer refusing, which fails the shard.
    pub fn take_flush(&mut self) -> Result<Option<TakenFlush>, EngineError> {
        self.ensure_open()?;
        self.shard
            .take_flush()
            .map_err(|e| self.fail(EngineError::Engine(e)))
    }

    /// Publishes the segment built from a taken flush. A failed build, or a
    /// segment the writer refuses, fails the shard: its documents are
    /// sequenced and in the translog, so a reopen replays them.
    ///
    /// # Errors
    ///
    /// As above.
    pub fn publish_flush(
        &mut self,
        built: Result<BuiltFlush, Box<FailedFlush>>,
    ) -> Result<(), EngineError> {
        self.shard
            .publish_flush(built)
            .map_err(|e| self.fail(EngineError::Engine(e)))
    }

    /// Sets the RAM the writer buffers before an automatic flush, in MiB.
    ///
    /// # Errors
    ///
    /// A size the writer refuses.
    pub fn set_ram_buffer_mb(&mut self, mb: f64) -> Result<(), EngineError> {
        self.shard
            .set_ram_buffer_mb(mb)
            .map_err(EngineError::Engine)
    }

    /// Fails the shard for a taken flush whose build was lost (it
    /// panicked): its documents can be neither published nor abandoned,
    /// and the translog replays them on a reopen.
    pub fn fail_build(&mut self, why: &str) -> EngineError {
        // ALLOC: error path; one reason a shard's life.
        self.fail(EngineError::Engine(why.to_owned()))
    }

    /// Whether a flush is in flight and the buffer has grown so far past it
    /// that the caller waits for it before adding more.
    pub fn flush_stalled(&self) -> bool {
        self.shard.flush_stalled()
    }

    /// Whether a refresh committed since the last merge was taken, so one
    /// may be due ([`Self::take_merge`]).
    pub fn merge_due(&self) -> bool {
        self.failure().is_none() && self.shard.merge_due()
    }

    /// The merge a full tier of small segments wants, when the node's gate
    /// allows it, to run without the shard; `None` when none is due.
    ///
    /// # Errors
    ///
    /// The take failing, counted as a failed merge, not a failed shard: the
    /// segments stay as they are.
    pub fn take_merge(&mut self) -> Result<Option<ShardMerge>, String> {
        if self.failure().is_some() {
            return Ok(None);
        }
        self.shard.take_merge()
    }

    /// Makes a merge the node's gate refused due again
    /// ([`Self::take_merge`] then retries it).
    pub fn retry_refused_merge(&mut self) {
        self.shard.retry_refused_merge();
    }

    /// Publishes a merge that ran; the next refresh commits it. A failed or
    /// refused merge leaves the segments as they were and does not fail the
    /// shard, as a merge failing in a refresh does not.
    ///
    /// # Errors
    ///
    /// The writer refusing the publish, counted as a failed merge.
    pub fn publish_merge(&mut self, ran: RanShardMerge) -> Result<bool, String> {
        let published = self.shard.publish_merge(ran)?;
        self.merged |= published;
        Ok(published)
    }

    /// Whether a published merge waits for a commit.
    pub fn merge_uncommitted(&self) -> bool {
        self.merged
    }

    /// Commits a published merge before a write: lookups by id read the
    /// last commit, so until then they seek every source segment. Not while
    /// a taken flush is in flight, which a commit may not run beside: the
    /// next write commits it then.
    pub(super) fn commit_merged(&mut self) -> Result<(), EngineError> {
        if self.merged && !self.shard.flush_in_flight() {
            self.commit()?;
        }
        Ok(())
    }

    /// Gives up the merge in flight, whose result is then only discarded.
    pub fn cancel_merge(&mut self) {
        self.shard.cancel_merge();
    }
}
