//! Cluster lifecycle timings and bounds: the settings poll, the retire wait and the stop drain,
//! the transport replay cache,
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

/// `serverless.lifecycle.stop_drain_millis`: no environment variable.
pub const STOP_DRAIN_MILLIS: IntSetting = IntSetting::new(
    "serverless.lifecycle.stop_drain_millis",
    0,
    0,
    60_000,
    Scope::Node,
    "How long a node told to stop (SIGTERM) answers not ready and keeps serving before it retires, in milliseconds, so a load balancer that steers by GET /_serverless/ready stops sending to it first; counted from an earlier drain. 0 retires at once. Read at node start.",
);

/// `serverless.transport.replay_capacity`: no environment variable.
pub const REPLAY_CAPACITY: IntSetting = IntSetting::new(
    "serverless.transport.replay_capacity",
    262_144,
    1_024,
    1_048_576,
    Scope::Node,
    "The most signed transport request nonces a node remembers; each is kept for one authentication window (the lease lifetime) after its signed time, up to two windows when clocks disagree. Past it every signed request is refused (403) until nonces expire, so a node takes up to this many signed requests per window. Each costs at most 115 bytes. Read at node start.",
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

/// `serverless.lease.refresh_millis` (`OSS_LEASE_REFRESH_MS`).
pub const LEASE_REFRESH_MILLIS: LongSetting = LongSetting::new(
    "serverless.lease.refresh_millis",
    0,
    0,
    3_600_000,
    Scope::Node,
    "How often a node reads the fleet's leases, in milliseconds; 0 reads them as often as its own lease is renewed. Read at node start.",
);

/// `serverless.lease.drain_settle_millis` (`OSS_DRAIN_SETTLE_MS`).
pub const DRAIN_SETTLE_MILLIS: LongSetting = LongSetting::new(
    "serverless.lease.drain_settle_millis",
    0,
    0,
    60_000,
    Scope::Node,
    "How long a draining node waits for the fleet to see it, in milliseconds; 0 waits two thirds of the lease lifetime, at most 60 s. Read at node start.",
);

/// `serverless.plugins.hint_gap_millis` (`OSS_PLUGIN_HINT_GAP_MS`).
pub const PLUGIN_HINT_GAP_MILLIS: IntSetting = IntSetting::new(
    "serverless.plugins.hint_gap_millis",
    10_000,
    1_000,
    3_600_000,
    Scope::Node,
    "The shortest time between two announcements of one plugin topic, in milliseconds. Read at node start.",
);

/// `serverless.janitor.every_millis` (`OSS_JANITOR_EVERY_MS`).
pub const JANITOR_EVERY_MILLIS: LongSetting = LongSetting::new(
    "serverless.janitor.every_millis",
    60_000,
    1,
    604_800_000,
    Scope::Node,
    "How often the janitor passes over the store, in milliseconds. Read at node start.",
);

/// `serverless.store_usage.enabled` (`OSS_STORE_USAGE`).
pub const STORE_USAGE_ENABLED: BoolSetting = BoolSetting::new(
    "serverless.store_usage.enabled",
    true,
    Scope::Node,
    "Count the store's requests and bytes per index and serve them at GET /_serverless/usage. Read at node start.",
);

/// `serverless.store_usage.max_indices` (`OSS_STORE_USAGE_MAX_INDICES`).
pub const STORE_USAGE_MAX_INDICES: IntSetting = IntSetting::new(
    "serverless.store_usage.max_indices",
    1000,
    1,
    1_000_000,
    Scope::Node,
    "How many indices the usage tracks before counting the rest together. Read at node start.",
);

/// `serverless.index_templates.enabled` (`OSS_INDEX_TEMPLATES`).
pub const INDEX_TEMPLATES_ENABLED: BoolSetting = BoolSetting::new(
    "serverless.index_templates.enabled",
    true,
    Scope::Node,
    "Serve the index template routes and apply a template at index create; it costs one marker GET on a create. Read at node start.",
);

/// `serverless.ingest.pipelines.enabled` (`OSS_INGEST_PIPELINES`).
pub const INGEST_PIPELINES_ENABLED: BoolSetting = BoolSetting::new(
    "serverless.ingest.pipelines.enabled",
    true,
    Scope::Node,
    "Serve the ingest pipeline routes and run the pipeline a write names. Read at node start.",
);

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[
    INDEX_TEMPLATES_ENABLED.setting(),
    INGEST_PIPELINES_ENABLED.setting(),
    JANITOR_EVERY_MILLIS.setting(),
    STORE_USAGE_ENABLED.setting(),
    STORE_USAGE_MAX_INDICES.setting(),
    LEASE_REFRESH_MILLIS.setting(),
    DRAIN_SETTLE_MILLIS.setting(),
    PLUGIN_HINT_GAP_MILLIS.setting(),
    SETTINGS_POLL_MILLIS.setting(),
    META_PROBE_MILLIS.setting(),
    RETIRE_TIMEOUT_MILLIS.setting(),
    STOP_DRAIN_MILLIS.setting(),
    REPLAY_CAPACITY.setting(),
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
