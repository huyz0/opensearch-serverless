//! One stock shard on a local directory, as `InternalEngine` keeps it: the
//! shared shard engine (`oss-shard-engine`) writes Lucene, the
//! [`translog`](crate::translog) makes each operation durable, and the
//! [`LocalCheckpointTracker`] follows which sequence numbers are processed
//! and persisted. A Java node opens what this writes, and this opens what
//! a Java node wrote ([spec](../../../../docs/specs/stock-local-engine/SPEC.md)).

mod deletion_policy;
mod error;
mod flush;
mod history;
mod open;
mod ops;
mod periodic;
mod recovering;
mod schema;
mod taken;

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use oss_shard_engine::Shard;

pub use deletion_policy::{CombinedDeletionPolicy, find_safe_commit};
pub use error::EngineError;
pub use flush::{PendingSync, SyncOutcome};
pub use history::HeldCommit;
pub use open::Clock;
pub use ops::Replicated;
pub use oss_doc::fast::{Fast, FastPlan};
pub use schema::Schema;
pub use taken::{BuiltFlush, FailedFlush, RanShardMerge, ShardMerge, TakenFlush, build_flush};

use crate::seqno::LocalCheckpointTracker;
use crate::translog::Translog;

/// A stock shard: Lucene, translog and checkpoints moved together.
pub struct LocalShard<'d> {
    shard: Shard<'d>,
    translog: Translog,
    tracker: LocalCheckpointTracker,
    history_uuid: String,
    /// The global checkpoint last given; the next sync persists it.
    global_checkpoint: i64,
    /// The global checkpoint the translog last persisted, which
    /// [`CombinedDeletionPolicy`] picks the safe commit by.
    synced_global_checkpoint: Arc<AtomicI64>,
    policy: Arc<CombinedDeletionPolicy>,
    max_unsafe_auto_id_timestamp: i64,
    min_retained_seq_no: i64,
    /// The local checkpoint of the last flush's commit: a refresh commits
    /// too, but rolls no translog generation.
    flushed_local_checkpoint: i64,
    /// Lucene holds writes no commit has.
    dirty: bool,
    /// Lucene holds a published merge no commit has: committed before the
    /// next write ([`LocalShard::commit_merged`]) or flush, not by a refresh,
    /// since searches see the same documents either way.
    merged: bool,
    /// Why the shard failed, once it has.
    failed: Option<String>,
    /// Translog operations kept for recovery sources: from each sequence
    /// number, how many holds.
    history_holds: std::collections::BTreeMap<i64, usize>,
    /// The format and analyzers it opened with, which a reopen keeps.
    schema: Schema,
}

impl std::fmt::Debug for LocalShard<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalShard")
            .field("translog", &self.translog)
            .field("tracker", &self.tracker)
            .field("history_uuid", &self.history_uuid)
            .finish_non_exhaustive()
    }
}

impl<'d> LocalShard<'d> {
    /// The shared engine, for reads (get, count) the stock engine does not
    /// change.
    pub fn shard(&self) -> &Shard<'d> {
        &self.shard
    }

    /// The translog's UUID, which every commit names.
    pub fn translog_uuid(&self) -> &str {
        self.translog.translog_uuid()
    }

    /// The history UUID, which every commit names.
    pub fn history_uuid(&self) -> &str {
        &self.history_uuid
    }

    /// The checkpoints: highest sequence number seen, persisted local
    /// checkpoint, and the global checkpoint last given.
    pub fn seq_no_stats(&self) -> crate::seqno::SeqNoStats {
        self.tracker.stats(self.global_checkpoint)
    }

    /// The local checkpoint of the safe commit: the newest commit whose
    /// operations are all under the persisted global checkpoint.
    pub fn safe_commit_local_checkpoint(&self) -> i64 {
        self.policy.safe_local_checkpoint()
    }

    /// The processed local checkpoint: every operation up to it is in
    /// Lucene (`getProcessedLocalCheckpoint`).
    pub fn processed_checkpoint(&self) -> i64 {
        self.tracker.processed_checkpoint()
    }

    /// The live document of `id`; with `realtime`, written since the last
    /// refresh too (a refresh commits first, with this shard's checkpoints).
    ///
    /// # Errors
    ///
    /// A failed shard, or a refresh or a segment failing.
    pub fn get(
        &mut self,
        id: &str,
        realtime: bool,
    ) -> Result<Option<oss_shard_engine::Fetched>, EngineError> {
        self.ensure_open()?;
        if realtime {
            self.refresh()?;
        }
        let point = self.point();
        self.shard.set_commit_point(Some(point));
        self.shard.get(id, false).map_err(EngineError::Engine)
    }

    /// The global checkpoint the next translog sync writes.
    pub fn set_global_checkpoint(&mut self, global_checkpoint: i64) {
        self.global_checkpoint = self.global_checkpoint.max(global_checkpoint);
        self.translog.set_global_checkpoint(self.global_checkpoint);
    }

    /// The global checkpoint the translog last persisted.
    pub fn synced_global_checkpoint(&self) -> i64 {
        self.synced_global_checkpoint.load(Ordering::Acquire)
    }

    /// What it writes by, with the mapping it holds now: a reopen of the
    /// same copy opens with it.
    pub fn schema(&self) -> Schema {
        // ALLOC: the copy's mapping, once a reopen.
        self.schema
            .with_mapping(Arc::new(self.shard.mapping().clone()))
    }

    /// Why the shard failed, if it has.
    pub fn failure(&self) -> Option<&str> {
        self.failed.as_deref()
    }

    /// Takes a document's new fields only once `gate` holds them
    /// ([`Shard::set_growth_gate`]): the cluster's mapping on a stock node.
    pub fn set_growth_gate(&mut self, gate: oss_shard_engine::GrowthGate) {
        self.shard.set_growth_gate(gate);
    }

    /// Starts a group of writes ([`Shard::begin_group`]): writes are taken
    /// again after a group that stopped at the gate.
    pub fn begin_group(&mut self) {
        self.shard.begin_group();
    }

    /// Follows a change of `index.knn.advanced.approximate_threshold`: the
    /// writer's next flushes and merges, and a reopen of this copy, use
    /// `threshold`. Nothing changes when it is the one in use.
    pub fn set_stock_faiss_build_threshold(&mut self, threshold: i32) {
        if self.schema.format.stock_faiss_build_threshold != threshold {
            self.schema.format.stock_faiss_build_threshold = threshold;
            self.shard.set_stock_faiss_build_threshold(threshold);
        }
    }

    fn ensure_open(&self) -> Result<(), EngineError> {
        match &self.failed {
            // ALLOC: error path; the reason, once a refused call.
            Some(reason) => Err(EngineError::Failed(reason.clone())),
            None => Ok(()),
        }
    }

    /// Fails the shard with `error` (`failEngine`): every later call is
    /// refused.
    fn fail(&mut self, error: EngineError) -> EngineError {
        if self.failed.is_none() {
            // ALLOC: error path; one reason a shard's life.
            self.failed = Some(error.to_string());
        }
        error
    }
}
