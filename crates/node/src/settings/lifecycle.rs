//! Cluster lifecycle timings and bounds: the settings poll, the retire wait,
//! background job limits, the scheduler and registry switches, the resident
//! page size and the tombstone sweep. Each is read once, at node start.

use oss_types::settings::{BoolSetting, IntSetting, LongSetting, Scope, Setting};

/// `serverless.cluster.settings_poll_millis` (`OSS_CLUSTER_SETTINGS_POLL_MS`).
pub const SETTINGS_POLL_MILLIS: IntSetting = IntSetting::new(
    "serverless.cluster.settings_poll_millis",
    10_000,
    1,
    3_600_000,
    Scope::Node,
    "How often a node reads the cluster settings register, in milliseconds. Read at node start.",
);

/// `serverless.cluster.meta_probe_millis` (`OSS_META_PROBE_MS`).
pub const META_PROBE_MILLIS: IntSetting = IntSetting::new(
    "serverless.cluster.meta_probe_millis",
    5_000,
    1,
    3_600_000,
    Scope::Node,
    "How often a node swaps a digest of the metadata it has applied with one random peer, in milliseconds. Makes no store request. Read at node start.",
);

/// `serverless.lifecycle.retire_timeout_millis` (`OSS_RETIRE_TIMEOUT_MS`).
pub const RETIRE_TIMEOUT_MILLIS: IntSetting = IntSetting::new(
    "serverless.lifecycle.retire_timeout_millis",
    25_000,
    0,
    3_600_000,
    Scope::Node,
    "How long a retiring node waits for in-flight work, in milliseconds. Read at node start.",
);

/// `serverless.lease.dead_backoff` (`OSS_DEAD_LEASE_BACKOFF`).
pub const DEAD_LEASE_BACKOFF: BoolSetting = BoolSetting::new(
    "serverless.lease.dead_backoff",
    false,
    Scope::Node,
    "Whether a node backs off from a lease holder that stopped renewing. Read at node start.",
);

/// `serverless.jobs.workers` (`OSS_JOBS_WORKERS`).
pub const JOBS_WORKERS: IntSetting = IntSetting::new(
    "serverless.jobs.workers",
    8,
    1,
    256,
    Scope::Node,
    "How many background jobs a node runs at once. Read at node start.",
);

/// `serverless.jobs.per_tenant` (`OSS_JOBS_PER_TENANT`).
pub const JOBS_PER_TENANT: IntSetting = IntSetting::new(
    "serverless.jobs.per_tenant",
    2,
    1,
    64,
    Scope::Node,
    "How many background jobs of one tenant run at once on a node. Read at node start.",
);

/// `serverless.jobs.queue` (`OSS_JOBS_QUEUE`).
pub const JOBS_QUEUE: IntSetting = IntSetting::new(
    "serverless.jobs.queue",
    64,
    1,
    100_000,
    Scope::Node,
    "How many background jobs may wait on a node before new ones are refused. Read at node start.",
);

/// `serverless.scheduler.refresh_millis` (`OSS_SCHEDULER_REFRESH_MS`).
pub const SCHEDULER_REFRESH_MILLIS: IntSetting = IntSetting::new(
    "serverless.scheduler.refresh_millis",
    300_000,
    1_000,
    3_600_000,
    Scope::Node,
    "How often the job scheduler re-reads its schedules, in milliseconds. Read at node start.",
);

/// `serverless.registry.revisions` (`OSS_REGISTRY_REVS`).
pub const REGISTRY_REVISIONS: BoolSetting = BoolSetting::new(
    "serverless.registry.revisions",
    false,
    Scope::Node,
    "Whether registries keep a change counter a tenant, so a scheduler re-reads only tenants that changed. Off: a change costs two requests more and a refresh reads every tenant. Read at node start.",
);

/// `serverless.registry.active_shards` (`OSS_REGISTRY_ACTIVE_SHARDS`).
pub const REGISTRY_ACTIVE_SHARDS: BoolSetting = BoolSetting::new(
    "serverless.registry.active_shards",
    true,
    Scope::Node,
    "Whether registries keep a bitmap of the shards that hold a tenant. Read at node start.",
);

/// `serverless.page_cache.resident_page_bytes` (`OSS_RESIDENT_PAGE_BYTES`).
pub const RESIDENT_PAGE_BYTES: LongSetting = LongSetting::new(
    "serverless.page_cache.resident_page_bytes",
    0,
    0,
    1 << 50,
    Scope::Node,
    "Bytes of page cache kept resident, outside eviction; 0 keeps none. Read at node start.",
);

/// `serverless.tombstones.sweep_millis` (`OSS_TOMBSTONE_SWEEP_MS`).
pub const TOMBSTONE_SWEEP_MILLIS: IntSetting = IntSetting::new(
    "serverless.tombstones.sweep_millis",
    3_600_000,
    0,
    604_800_000,
    Scope::Node,
    "How often deleted-index tombstones are swept, in milliseconds; 0 turns the sweep off. Read at node start.",
);

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[
    SETTINGS_POLL_MILLIS.setting(),
    META_PROBE_MILLIS.setting(),
    RETIRE_TIMEOUT_MILLIS.setting(),
    DEAD_LEASE_BACKOFF.setting(),
    JOBS_WORKERS.setting(),
    JOBS_PER_TENANT.setting(),
    JOBS_QUEUE.setting(),
    SCHEDULER_REFRESH_MILLIS.setting(),
    REGISTRY_REVISIONS.setting(),
    REGISTRY_ACTIVE_SHARDS.setting(),
    RESIDENT_PAGE_BYTES.setting(),
    TOMBSTONE_SWEEP_MILLIS.setting(),
];
