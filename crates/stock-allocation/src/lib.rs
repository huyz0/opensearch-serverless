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

pub mod changes;
pub mod copy;
pub mod delay;
pub mod error;
pub mod ids;
pub mod java_hash;
pub mod metadata_update;
pub mod nodes;
pub mod service;
pub mod settings;
pub mod unassigned;

#[cfg(test)]
mod testkit;

pub use copy::{Copy, ShardId};
pub use delay::{DelayClock, delayed_unassigned_count, next_delayed_allocation};
pub use error::AllocationError;
pub use ids::{AllocationIds, SequenceIds};
pub use metadata_update::StaleShard;
pub use nodes::RoutingNodes;
pub use service::{AllocationService, CopyRef, FailedShard, Outcome};

/// The time of a round: the monotonic clock for delays, the wall clock
/// for unassigned infos.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Clock {
    /// `System.nanoTime()`.
    pub nanos: i64,
    /// `System.currentTimeMillis()`.
    pub millis: i64,
}
