//! The settings that say when a state replica snapshots, and who writes
//! the file.

use oss_types::settings::{LongSetting, Scope};

/// `serverless.state.snapshot_every`: applied entries between snapshots.
pub const SNAPSHOT_EVERY: LongSetting = LongSetting::new(
    "serverless.state.snapshot_every",
    100_000,
    0,
    1_000_000_000,
    Scope::Node,
    "Entries applied between snapshots of a state replica; 0 never snapshots.",
);
/// `serverless.state.snapshot_log_bytes`: log bytes between snapshots.
pub const SNAPSHOT_LOG_BYTES: LongSetting = LongSetting::new(
    "serverless.state.snapshot_log_bytes",
    16 << 20,
    0,
    1 << 40,
    Scope::Node,
    "Bytes of applied entries, or the registers' size if larger, between snapshots of a state replica; 0 snapshots by entry count only.",
);
/// `serverless.state.snapshot_writers`: threads writing a node's snapshots.
pub const SNAPSHOT_WRITERS: LongSetting = LongSetting::new(
    "serverless.state.snapshot_writers",
    2,
    0,
    64,
    Scope::Node,
    "Threads, shared by every state group on the node, that write the groups' snapshots of at least `serverless.state.snapshot_inline_bytes` while the groups go on applying; 0 has each group's driver write its own, holding its applies.",
);
/// `serverless.state.snapshot_chunk_bytes`: bytes of a snapshot per message.
pub const SNAPSHOT_CHUNK_BYTES: LongSetting = LongSetting::new(
    "serverless.state.snapshot_chunk_bytes",
    1 << 20,
    4_096,
    8 << 20,
    Scope::Node,
    "Bytes of a snapshot a state leader sends in one message.",
);
/// `serverless.state.snapshot_inline_bytes`: the size below which a
/// group's driver writes its own snapshot.
pub const SNAPSHOT_INLINE_BYTES: LongSetting = LongSetting::new(
    "serverless.state.snapshot_inline_bytes",
    8 << 20,
    0,
    1 << 40,
    Scope::Node,
    "Registers' bytes below which a state group's driver writes its snapshot itself, holding its applies for a few milliseconds, instead of handing it to the `serverless.state.snapshot_writers` threads; 0 hands every snapshot off.",
);
