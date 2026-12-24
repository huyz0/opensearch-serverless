//! The shard get and multi-get: `GetRequest`, `GetResponse`,
//! `MultiGetShardRequest` and `MultiGetShardResponse`.

/// The action names of the shard get and multi-get.
pub mod actions {
    /// The shard-level get (`GetAction.NAME` plus `[s]`).
    pub const GET_SHARD: &str = "indices:data/read/get[s]";
    /// The shard-level multi-get
    /// (`TransportShardMultiGetAction.ACTION_NAME` plus `[s]`).
    pub const MGET_SHARD: &str = "indices:data/read/mget[shard][s]";
}
