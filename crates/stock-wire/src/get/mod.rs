//! The shard get and multi-get: `GetRequest`, `GetResponse`,
//! `MultiGetShardRequest` and `MultiGetShardResponse`. `GetResponse` writes
//! its `GetResult` alone, so [`GetResult`] reads and writes it.

pub mod request;
pub mod result;

pub use request::{
    GetRequest, MultiGetFailure, MultiGetItem, MultiGetShardItem, MultiGetShardRequest,
    MultiGetShardResponse, SingleShardHeader,
};
pub use result::{Found, GetResult};

/// The action names of the shard get and multi-get.
pub mod actions {
    /// The shard-level get (`GetAction.NAME` plus `[s]`).
    pub const GET_SHARD: &str = "indices:data/read/get[s]";
    /// The shard-level multi-get
    /// (`TransportShardMultiGetAction.ACTION_NAME` plus `[s]`).
    pub const MGET_SHARD: &str = "indices:data/read/mget[shard][s]";
}
