//! The shard engine through its public API, one module a concern.

mod context_aware_cost;
mod fast_trusted;
mod ops;
mod segment_merge;
mod segment_merge_failure;
mod segment_merge_knn;
mod shard;
mod shard_commit_data;
mod shard_docs;
mod shard_get;
mod shard_growth;
mod shard_knn;
mod shard_percolator;
mod shard_read_ahead;
mod shard_replay;
mod shard_taken_flush;
mod wildcard_merge;
