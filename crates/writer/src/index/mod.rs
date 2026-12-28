//! A shard's index and delete operations as `InternalEngine` runs them on
//! a primary: versions, version conflicts, sequence numbers and soft
//! deletes, with no local translog (the node's write log is the
//! translog, as `DiscardingTranslogManager` leaves it).
//!
//! Ported from `IndexingStrategyPlanner`, `DeletionStrategyPlanner`,
//! `VersionType`, `LiveVersionMap` and `VersionsAndSeqNoResolver` (server,
//! OpenSearch 3.10).

mod ids;
pub mod knn;
mod lookup;
mod plan;
mod scan;
mod shard;
mod version;
mod versions;

pub use ids::{LiveId, live_ids_after};
/// The reader a shard's count runs over ([`Shard::count_with`]).
pub use lucene_search::directory_reader::DirectoryReader;
pub use plan::{
    Current, Expect, Plan, UNASSIGNED_SEQ_NO, plan, validate, validation_failed, version_errors,
};
pub use scan::{Scanned, scan_live};
pub use shard::growth::{DEFERRED_MARK, GROWTH_MARK, GrowthGate};
pub use shard::{
    Fetched, FlushCredit, FlushGate, LOCAL_CHECKPOINT_KEY, MergeGate, MergeGuard, MergeSettings,
    MergeSource, NO_OPS_PERFORMED, Outcome, Refused, Shard, Written,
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
