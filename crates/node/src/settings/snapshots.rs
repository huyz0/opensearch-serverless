//! The snapshot switches, bounds and stock-repository roots as cluster
//! settings, each read from the register once at node start.

use oss_types::settings::{BoolSetting, IntSetting, LongSetting, Scope, Setting, StrSetting};

/// `serverless.snapshots.enabled` (`OSS_SNAPSHOTS_ENABLED`).
pub const ENABLED: BoolSetting = BoolSetting::new(
    "serverless.snapshots.enabled",
    true,
    Scope::Node,
    "Serve the snapshot repository and snapshot read routes. Read at node start.",
);

/// `serverless.snapshots.take.enabled` (`OSS_SNAPSHOTS_TAKE_ENABLED`).
pub const TAKE_ENABLED: BoolSetting = BoolSetting::new(
    "serverless.snapshots.take.enabled",
    true,
    Scope::Node,
    "Take shallow snapshots, beside the snapshot routes. Read at node start.",
);

/// `serverless.snapshots.take.capture_aliases` (`OSS_SNAPSHOTS_TAKE_CAPTURE_ALIASES`).
pub const TAKE_CAPTURE_ALIASES: BoolSetting = BoolSetting::new(
    "serverless.snapshots.take.capture_aliases",
    false,
    Scope::Node,
    "A take records each index's aliases in the snapshot. Off until every reader of the repository carries them. Read at node start.",
);

/// `serverless.snapshots.take.partial_shards` (`OSS_SNAPSHOTS_TAKE_PARTIAL_SHARDS`).
pub const TAKE_PARTIAL_SHARDS: BoolSetting = BoolSetting::new(
    "serverless.snapshots.take.partial_shards",
    false,
    Scope::Node,
    "With partial=true a take keeps an index whose shard published no commit and records the shard as failed. Read at node start.",
);

/// `serverless.snapshots.take.capture_global_state` (`OSS_SNAPSHOTS_TAKE_CAPTURE_GLOBAL_STATE`).
pub const TAKE_CAPTURE_GLOBAL_STATE: BoolSetting = BoolSetting::new(
    "serverless.snapshots.take.capture_global_state",
    false,
    Scope::Node,
    "A take with include_global_state records the cluster settings, templates, pipelines and stored scripts. Read at node start.",
);

/// `serverless.snapshots.restore.enabled` (`OSS_SNAPSHOTS_RESTORE_ENABLED`).
pub const RESTORE_ENABLED: BoolSetting = BoolSetting::new(
    "serverless.snapshots.restore.enabled",
    true,
    Scope::Node,
    "Restore shallow snapshots, beside the take. Read at node start.",
);

/// `serverless.snapshots.restore.background.enabled` (`OSS_SNAPSHOTS_RESTORE_BACKGROUND_ENABLED`).
pub const RESTORE_BACKGROUND_ENABLED: BoolSetting = BoolSetting::new(
    "serverless.snapshots.restore.background.enabled",
    false,
    Scope::Node,
    "Answer a restore that does not wait once its checks pass and copy on a thread; a copy failure is no longer returned to the caller. Read at node start.",
);

/// `serverless.snapshots.restore.background.max` (`OSS_SNAPSHOTS_RESTORE_BACKGROUND_MAX`).
pub const RESTORE_BACKGROUND_MAX: IntSetting = IntSetting::new(
    "serverless.snapshots.restore.background.max",
    2,
    1,
    16,
    Scope::Node,
    "The most background restores copying at once. Read at node start.",
);

/// `serverless.snapshots.restore.background.grace_millis` (`OSS_SNAPSHOTS_RESTORE_BACKGROUND_GRACE_MILLIS`).
pub const RESTORE_BACKGROUND_GRACE_MILLIS: LongSetting = LongSetting::new(
    "serverless.snapshots.restore.background.grace_millis",
    30_000,
    0,
    86_400_000,
    Scope::Node,
    "How long a shutdown waits for a background copy to stop, in milliseconds. Read at node start.",
);

/// `serverless.snapshots.stock.enabled` (`OSS_SNAPSHOTS_STOCK_ENABLED`).
pub const STOCK_ENABLED: BoolSetting = BoolSetting::new(
    "serverless.snapshots.stock.enabled",
    false,
    Scope::Node,
    "Restore from a stock OpenSearch repository. Off: reading another system's files is opt-in. Read at node start.",
);

/// `serverless.snapshots.stock.fs_roots` (`OSS_STOCK_REPO_ROOTS`).
pub const STOCK_FS_ROOTS: StrSetting = StrSetting::new(
    "serverless.snapshots.stock.fs_roots",
    "",
    Scope::Node,
    "Comma-separated directories a stock fs repository may sit under for a restore; none by default, so none is readable. Read at node start.",
);

/// `serverless.snapshots.stock.s3_roots` (`OSS_STOCK_REPO_S3_ROOTS`).
pub const STOCK_S3_ROOTS: StrSetting = StrSetting::new(
    "serverless.snapshots.stock.s3_roots",
    "",
    Scope::Node,
    "Comma-separated bucket or bucket/prefix roots a stock s3 repository may sit under for a restore; none by default. Read at node start.",
);

/// `serverless.snapshots.stock.restore_fanout` (`OSS_STOCK_RESTORE_FANOUT`).
pub const STOCK_RESTORE_FANOUT: IntSetting = IntSetting::new(
    "serverless.snapshots.stock.restore_fanout",
    8,
    1,
    64,
    Scope::Node,
    "How many metadata blobs a stock restore reads at once. Read at node start.",
);

/// `serverless.snapshots.stock.export.enabled` (`OSS_SNAPSHOTS_STOCK_EXPORT_ENABLED`).
pub const STOCK_EXPORT_ENABLED: BoolSetting = BoolSetting::new(
    "serverless.snapshots.stock.export.enabled",
    false,
    Scope::Node,
    "Export a snapshot into a stock repository. Off: it copies the tenant's bytes out of the deployment. Read at node start.",
);

/// `serverless.snapshots.stock.export.fs_roots` (`OSS_STOCK_EXPORT_FS_ROOTS`).
pub const STOCK_EXPORT_FS_ROOTS: StrSetting = StrSetting::new(
    "serverless.snapshots.stock.export.fs_roots",
    "",
    Scope::Node,
    "Comma-separated directories an export may write a stock fs repository under; none by default, so none is writable. Read at node start.",
);

/// `serverless.snapshots.stock.export.s3_roots` (`OSS_STOCK_EXPORT_S3_ROOTS`).
pub const STOCK_EXPORT_S3_ROOTS: StrSetting = StrSetting::new(
    "serverless.snapshots.stock.export.s3_roots",
    "",
    Scope::Node,
    "Comma-separated bucket or bucket/prefix roots an export may write a stock s3 repository under; none by default. Read at node start.",
);

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[
    ENABLED.setting(),
    TAKE_ENABLED.setting(),
    TAKE_CAPTURE_ALIASES.setting(),
    TAKE_PARTIAL_SHARDS.setting(),
    TAKE_CAPTURE_GLOBAL_STATE.setting(),
    RESTORE_ENABLED.setting(),
    RESTORE_BACKGROUND_ENABLED.setting(),
    RESTORE_BACKGROUND_MAX.setting(),
    RESTORE_BACKGROUND_GRACE_MILLIS.setting(),
    STOCK_ENABLED.setting(),
    STOCK_FS_ROOTS.setting(),
    STOCK_S3_ROOTS.setting(),
    STOCK_RESTORE_FANOUT.setting(),
    STOCK_EXPORT_ENABLED.setting(),
    STOCK_EXPORT_FS_ROOTS.setting(),
    STOCK_EXPORT_S3_ROOTS.setting(),
];

/// The settings that bound which directories and buckets a stock restore
/// reads and a stock export writes. Only the security administrator writes
/// them, and a snapshot restore leaves them as they are.
pub const ROOT_KEYS: [&str; 4] = [
    "serverless.snapshots.stock.fs_roots",
    "serverless.snapshots.stock.s3_roots",
    "serverless.snapshots.stock.export.fs_roots",
    "serverless.snapshots.stock.export.s3_roots",
];
