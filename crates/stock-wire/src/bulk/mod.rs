//! The shard bulk: `BulkShardRequest`, its primary and replica wrappers,
//! `BulkShardResponse` and `ReplicationResponse.ShardInfo`.

/// The action names of the shard bulk.
pub mod actions {
    /// `BulkAction.NAME`: the bulk a coordinator receives.
    pub const BULK: &str = "indices:data/write/bulk";
    /// The shard bulk a coordinator sends to the primary's node
    /// (`TransportShardBulkAction.ACTION_NAME`).
    pub const BULK_SHARD: &str = "indices:data/write/bulk[s]";
    /// The primary phase of the shard bulk.
    pub const BULK_SHARD_PRIMARY: &str = "indices:data/write/bulk[s][p]";
    /// The replica phase of the shard bulk.
    pub const BULK_SHARD_REPLICA: &str = "indices:data/write/bulk[s][r]";
}
