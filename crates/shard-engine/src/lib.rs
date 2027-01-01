//! A shard's index and delete operations as `InternalEngine` runs them on
//! a primary: versions, version conflicts, sequence numbers and soft
//! deletes, over a Lucene directory. Shared by both index engines (ADR
//! 0218, section 8): the serverless writer, whose node write log is the
//! translog (as `DiscardingTranslogManager` leaves it), and the stock
//! engine, which adds a local translog.
//!
//! Ported from `IndexingStrategyPlanner`, `DeletionStrategyPlanner`,
//! `VersionType`, `LiveVersionMap` and `VersionsAndSeqNoResolver` (server,
//! OpenSearch 3.10).

pub mod ids;
pub mod knn;
mod live_ids;
mod lookup;
mod plan;
mod scan;
mod shard;
mod version;
mod versions;

pub use live_ids::{LiveId, live_ids_after};
/// The reader a shard's count runs over ([`Shard::count_with`]).
pub use lucene_search::directory_reader::DirectoryReader;
pub use plan::{
    Current, Expect, Plan, UNASSIGNED_SEQ_NO, plan, validate, validation_failed, version_errors,
};
pub use scan::{Scanned, scan_live, seq_nos_above};
pub use shard::growth::{DEFERRED_MARK, GROWTH_MARK, GrowthGate};
pub use shard::taken::{BuiltFlush, FailedFlush, TakenFlush, build_flush};
pub use shard::taken_merge::{RanShardMerge, ShardMerge};
pub use shard::{
    CommitPoint, Fetched, FlushCredit, FlushGate, HISTORY_UUID_KEY, LOCAL_CHECKPOINT_KEY,
    MAX_SEQ_NO_KEY, MAX_UNSAFE_AUTO_ID_TIMESTAMP_KEY, MIN_RETAINED_SEQ_NO_KEY, MergeGate,
    MergeGuard, MergeSettings, MergeSource, NO_OPS_PERFORMED, Outcome, Recovered, Refused, Shard,
    TRANSLOG_UUID_KEY, Written,
};
pub use shard::{GroupingScript, GroupingValue};
pub use version::{MATCH_ANY, MATCH_DELETED, NOT_FOUND, VersionType};
pub use versions::{GC_DELETES_MILLIS, VersionMap};

impl Default for Expect {
    fn default() -> Self {
        Expect {
            version: MATCH_ANY,
            version_type: VersionType::Internal,
            if_seq_no: UNASSIGNED_SEQ_NO,
            if_primary_term: 0,
        }
    }
}
