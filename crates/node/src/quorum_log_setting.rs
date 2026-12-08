//! The quorum write log replica's settings (docs/specs/ebs-quorum-log,
//! part 1b): whether this node serves as a replica of other nodes' logs,
//! its transport lane and its journal's size. All read once at start.

use oss_types::settings::{BoolSetting, IntSetting, LongSetting, Scope, Setting};

/// `serverless.wal.node_log.quorum.replica.enabled`: whether this node keeps
/// replicas of other nodes' quorum write logs, in `quorum-log/` of its local
/// copy directory. Off by default; read at start.
pub const REPLICA_ENABLED: BoolSetting = BoolSetting::new(
    "serverless.wal.node_log.quorum.replica.enabled",
    false,
    Scope::Node,
    "Whether this node keeps replicas of other nodes' quorum write logs in its local copy directory; read at start.",
);

/// `serverless.wal.node_log.quorum.replica.workers`: workers of the lane that
/// answers the replica's actions. A worker is held until its group's fsync,
/// so at most this many calls share one fsync (provisional default).
pub const REPLICA_WORKERS: IntSetting = IntSetting::new(
    "serverless.wal.node_log.quorum.replica.workers",
    16,
    1,
    256,
    Scope::Node,
    "Workers of the lane answering quorum write log replica actions; read at start.",
);

/// `serverless.wal.node_log.quorum.replica.queue`: replica calls that may
/// wait for a worker; past it a call is refused busy.
pub const REPLICA_QUEUE: IntSetting = IntSetting::new(
    "serverless.wal.node_log.quorum.replica.queue",
    32,
    1,
    1_024,
    Scope::Node,
    "Quorum write log replica calls queued before this node answers busy; read at start.",
);

/// `serverless.wal.node_log.quorum.replica.max_bytes`: journal bytes past
/// which appends are refused full (64 GiB; at least 256 MiB).
pub const REPLICA_MAX_BYTES: LongSetting = LongSetting::new(
    "serverless.wal.node_log.quorum.replica.max_bytes",
    64 << 30,
    256 << 20,
    1 << 50,
    Scope::Node,
    "Bytes of quorum write log journal this node keeps before refusing appends; read at start.",
);

/// The quorum log replica a node runs (docs/specs/ebs-quorum-log, part 1b).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuorumConfig {
    /// Workers of its lane.
    pub workers: usize,
    /// Calls that may wait for a worker.
    pub queue: usize,
    /// Journal bytes past which appends are refused.
    pub max_bytes: u64,
}

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[
    REPLICA_ENABLED.setting(),
    REPLICA_WORKERS.setting(),
    REPLICA_QUEUE.setting(),
    REPLICA_MAX_BYTES.setting(),
];
