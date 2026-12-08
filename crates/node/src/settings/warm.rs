//! Warm copy: how a joining reader fills its page cache from its peers, and
//! how a node serves them. Each is read from the cluster register once, at
//! node start.

use oss_types::settings::{BoolSetting, IntSetting, LongSetting, Scope, Setting};

/// `serverless.warm.on_join` (`OSS_WARM_ON_JOIN`).
pub const ON_JOIN: BoolSetting = BoolSetting::new(
    "serverless.warm.on_join",
    false,
    Scope::Node,
    "Answer a joining reader with this node's cached pages. Needs the page cache directory. Off by default: it costs peers CPU and bandwidth. Read at node start.",
);

/// `serverless.warm.width` (`OSS_WARM_WIDTH`).
pub const WIDTH: IntSetting = IntSetting::new(
    "serverless.warm.width",
    2,
    1,
    64,
    Scope::Node,
    "How many peers a joining reader asks for each shard. Read at node start.",
);

/// `serverless.warm.max_shards` (`OSS_WARM_MAX_SHARDS`).
pub const MAX_SHARDS: IntSetting = IntSetting::new(
    "serverless.warm.max_shards",
    1000,
    1,
    1_000_000,
    Scope::Node,
    "The most shards a joining reader warms. Read at node start.",
);

/// `serverless.warm.max_bytes` (`OSS_WARM_MAX_BYTES`).
pub const MAX_BYTES: LongSetting = LongSetting::new(
    "serverless.warm.max_bytes",
    8_589_934_592,
    1,
    1 << 50,
    Scope::Node,
    "The most bytes a joining reader copies from its peers. Read at node start.",
);

/// `serverless.warm.max_concurrent` (`OSS_WARM_MAX_CONCURRENT`).
pub const MAX_CONCURRENT: IntSetting = IntSetting::new(
    "serverless.warm.max_concurrent",
    2,
    1,
    64,
    Scope::Node,
    "How many shards a joining reader warms at once. Read at node start.",
);

/// `serverless.warm.ready_percent` (`OSS_WARM_READY_PERCENT`).
pub const READY_PERCENT: IntSetting = IntSetting::new(
    "serverless.warm.ready_percent",
    90,
    1,
    100,
    Scope::Node,
    "The percent of the hot set warmed before the joining reader says it is ready. Read at node start.",
);

/// `serverless.warm.max_wait_seconds` (`OSS_WARM_MAX_WAIT_SECONDS`).
pub const MAX_WAIT_SECONDS: IntSetting = IntSetting::new(
    "serverless.warm.max_wait_seconds",
    60,
    1,
    86_400,
    Scope::Node,
    "The longest a joining reader waits to be ready, in seconds; capped at 300. Read at node start.",
);

/// `serverless.warm.bytes_per_second` (`OSS_WARM_BYTES_PER_SECOND`).
pub const BYTES_PER_SECOND: LongSetting = LongSetting::new(
    "serverless.warm.bytes_per_second",
    268_435_456,
    1,
    1 << 50,
    Scope::Node,
    "The rate a joining reader copies pages at, in bytes a second. Read at node start.",
);

/// `serverless.warm.parallel_peers` (`OSS_WARM_PARALLEL_PEERS`).
pub const PARALLEL_PEERS: IntSetting = IntSetting::new(
    "serverless.warm.parallel_peers",
    4,
    1,
    64,
    Scope::Node,
    "How many peers a joining reader copies from at once. Read at node start.",
);

/// `serverless.warm.open_parallel` (`OSS_WARM_OPEN_PARALLEL`).
pub const OPEN_PARALLEL: IntSetting = IntSetting::new(
    "serverless.warm.open_parallel",
    8,
    1,
    64,
    Scope::Node,
    "How many shards a joining reader opens at once while warming. Read at node start.",
);

/// `serverless.warm.serve_bytes_per_second` (`OSS_WARM_SERVE_BYTES_PER_SECOND`).
pub const SERVE_BYTES_PER_SECOND: LongSetting = LongSetting::new(
    "serverless.warm.serve_bytes_per_second",
    134_217_728,
    1,
    1 << 50,
    Scope::Node,
    "The rate a node serves pages to joining readers at, in bytes a second. Read at node start.",
);

/// `serverless.warm.serve_adaptive` (`OSS_WARM_SERVE_ADAPTIVE`).
pub const SERVE_ADAPTIVE: BoolSetting = BoolSetting::new(
    "serverless.warm.serve_adaptive",
    false,
    Scope::Node,
    "Slow the serve rate while the node is busy with its own searches. Read at node start.",
);

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[
    ON_JOIN.setting(),
    WIDTH.setting(),
    MAX_SHARDS.setting(),
    MAX_BYTES.setting(),
    MAX_CONCURRENT.setting(),
    READY_PERCENT.setting(),
    MAX_WAIT_SECONDS.setting(),
    BYTES_PER_SECOND.setting(),
    PARALLEL_PEERS.setting(),
    OPEN_PARALLEL.setting(),
    SERVE_BYTES_PER_SECOND.setting(),
    SERVE_ADAPTIVE.setting(),
];
