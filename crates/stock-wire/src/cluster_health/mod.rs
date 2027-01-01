//! `cluster:monitor/health`: a node asks the elected cluster manager for
//! the cluster's health, as `GET _cluster/health` does through a Java node
//! without `local=true`.
//!
//! Ported from `server/src/main/java/org/opensearch/action/admin/cluster/health/ClusterHealthRequest.java`,
//! `ClusterHealthResponse.java` and `server/src/main/java/org/opensearch/cluster/health/ClusterStateHealth.java`,
//! `ClusterIndexHealth.java` and `ClusterShardHealth.java` at 3.10.0. Every
//! peer this crate talks to is at 2.19.0 or later, so the fields added at
//! 2.5.0, 2.6.0 and 2.17.0 are always on the wire.

mod request;
mod response;

pub use request::ClusterHealthRequest;
pub use response::{ClusterHealthResponse, IndexHealth, ShardHealth, StateHealth};

/// The action names.
pub mod actions {
    /// `ClusterHealthAction.NAME`.
    pub const HEALTH: &str = "cluster:monitor/health";
}

/// `ClusterHealthRequest.Level`'s ordinals.
pub mod level {
    /// `CLUSTER`.
    pub const CLUSTER: i32 = 0;
    /// `INDICES`.
    pub const INDICES: i32 = 1;
    /// `SHARDS`.
    pub const SHARDS: i32 = 2;
    /// `AWARENESS_ATTRIBUTES`.
    pub const AWARENESS_ATTRIBUTES: i32 = 3;
}

/// The most indices or shards read in one message.
pub const MAX_ENTRIES: usize = 1 << 20;
