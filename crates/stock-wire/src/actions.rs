//! The stock action names this crate's messages travel under.
//!
//! From the `NAME` constants and the `[s]`, `[p]` and `[r]` suffixes
//! `TransportReplicationAction` adds, at 3.10.0. A family's module adds its
//! own names here, one line each.

/// `BulkAction.NAME`: the bulk a coordinator receives.
pub const BULK: &str = "indices:data/write/bulk";
/// The shard bulk the coordinator sends a primary's node
/// (`TransportShardBulkAction.ACTION_NAME`).
pub const BULK_SHARD: &str = "indices:data/write/bulk[s]";
/// The primary phase of the shard bulk.
pub const BULK_SHARD_PRIMARY: &str = "indices:data/write/bulk[s][p]";
/// The replica phase of the shard bulk.
pub const BULK_SHARD_REPLICA: &str = "indices:data/write/bulk[s][r]";
/// The shard-level get (`GetAction.NAME` plus `[s]`).
pub const GET_SHARD: &str = "indices:data/read/get[s]";
/// The shard-level multi-get (`TransportShardMultiGetAction.ACTION_NAME` plus `[s]`).
pub const MGET_SHARD: &str = "indices:data/read/mget[shard][s]";
