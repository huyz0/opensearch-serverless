//! Stock OpenSearch's shard allocation at 3.10.0, sans-IO, for a Rust
//! cluster manager in a stock cluster
//! ([ADR 0218](../../docs/adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md)).
//!
//! The routing core of `AllocationService`: the routing table turned into
//! nodes and copies ([`RoutingNodes`]), starting and failing copies,
//! dropping a departed node's copies with in-sync replica promotion, the
//! in-sync sets and primary terms those moves imply, and the unassigned
//! infos and delayed allocation of copies whose node left. The host gives
//! each round the clock, new allocation ids and the delay times it kept
//! from the round before.

pub mod allocation;
mod auto_expand;
mod balancer;
mod changes;
pub mod cluster_info;
mod copy;
pub mod deciders;
pub mod decision;
mod delay;
mod error;
pub mod gateway;
mod ids;
mod java_hash;
mod java_order;
mod java_text;
mod metadata_update;
mod nodes;
pub mod random;
mod reroute;
mod service;
mod settings;
mod summary;
pub mod unassigned;

#[cfg(test)]
mod testkit;

pub use allocation::{DebugMode, RoutingAllocation};
pub use cluster_info::{ClusterInfo, DiskUsage, ReservedSpace, ShardSizes};
pub use copy::{Copy, ShardId};
pub use deciders::Deciders;
pub use decision::{Decision, Kind};
pub use delay::{DelayClock, delayed_unassigned_count, next_delayed_allocation};
pub use error::AllocationError;
pub use gateway::{Fetch, FetchAnswer, FetchKind, GatewayCache};
pub use ids::{AllocationIds, SequenceIds};
pub use metadata_update::StaleShard;
pub use nodes::{RoutingNode, RoutingNodes};
pub use random::{Lcg, Randomness};
pub use service::{AllocationService, CopyRef, FailedShard, Host, Outcome};
pub use settings::cluster_settings;

/// The time of a round: the monotonic clock for delays, the wall clock
/// for unassigned infos.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Clock {
    /// `System.nanoTime()`.
    pub nanos: i64,
    /// `System.currentTimeMillis()`.
    pub millis: i64,
}
