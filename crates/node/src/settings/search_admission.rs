//! How a node admits searches: the bounded queue, the slot gate and the
//! forwarded shard search. Each is read from the cluster register once, at
//! node start.

use oss_types::settings::{BoolSetting, IntSetting, LongSetting, Scope, Setting};

/// `serverless.search.queue.size` (`OSS_SEARCH_QUEUE_SIZE`): searches that may wait for a worker; 0 is off.
pub const QUEUE_SIZE: IntSetting = IntSetting::new(
    "serverless.search.queue.size",
    0,
    0,
    1_000_000,
    Scope::Node,
    "How many searches may wait for a worker before the node refuses; 0 turns the queue off. An alternative to search.slots. Read at node start.",
);

/// `serverless.search.queue.tenant_share_pct` (`OSS_SEARCH_TENANT_SHARE_PCT`).
pub const QUEUE_TENANT_SHARE_PCT: IntSetting = IntSetting::new(
    "serverless.search.queue.tenant_share_pct",
    25,
    1,
    100,
    Scope::Node,
    "The most of the search queue one tenant may hold, as a percent. Read at node start.",
);

/// `serverless.search.queue.reserved_workers` (`OSS_SEARCH_RESERVED_WORKERS`).
pub const QUEUE_RESERVED_WORKERS: IntSetting = IntSetting::new(
    "serverless.search.queue.reserved_workers",
    8,
    0,
    10_000,
    Scope::Node,
    "Workers kept for requests other than searches while the search queue is on. Read at node start.",
);

/// `serverless.search.queue.wait_millis` (`OSS_SEARCH_QUEUE_WAIT_MS`).
pub const QUEUE_WAIT_MILLIS: LongSetting = LongSetting::new(
    "serverless.search.queue.wait_millis",
    30_000,
    1,
    600_000,
    Scope::Node,
    "The longest a queued search waits for a worker, in milliseconds. Read at node start.",
);

/// `serverless.search.slots` (`OSS_SEARCH_SLOTS`): concurrent searches; 0 is off.
pub const SLOTS: IntSetting = IntSetting::new(
    "serverless.search.slots",
    0,
    0,
    10_000,
    Scope::Node,
    "How many searches run at once on a node; 0 turns the slot gate off. An alternative to search.queue.size. Read at node start.",
);

/// `serverless.search.slots.fair_share_pct` (`OSS_SEARCH_FAIR_SHARE_PCT`).
pub const SLOTS_FAIR_SHARE_PCT: IntSetting = IntSetting::new(
    "serverless.search.slots.fair_share_pct",
    25,
    1,
    100,
    Scope::Node,
    "The most of the slots one tenant may hold when others wait, as a percent. Read at node start.",
);

/// `serverless.search.slots.wait_millis` (`OSS_SEARCH_WAIT_MS`).
pub const SLOTS_WAIT_MILLIS: LongSetting = LongSetting::new(
    "serverless.search.slots.wait_millis",
    1_000,
    0,
    60_000,
    Scope::Node,
    "The longest a search waits for a slot, in milliseconds. Read at node start.",
);

/// `serverless.search.slots.max_waiters_pct` (`OSS_SEARCH_MAX_WAITERS_PCT`).
pub const SLOTS_MAX_WAITERS_PCT: IntSetting = IntSetting::new(
    "serverless.search.slots.max_waiters_pct",
    50,
    0,
    100,
    Scope::Node,
    "How many searches may wait for a slot, as a percent of the workers. Read at node start.",
);

/// `serverless.search.shard_action.enabled` (`OSS_SEARCH_SHARD_ACTION`).
pub const SHARD_ACTION_ENABLED: BoolSetting = BoolSetting::new(
    "serverless.search.shard_action.enabled",
    true,
    Scope::Node,
    "Serve the Java shell's forwarded shard search. Read at node start.",
);

/// `serverless.search.shard_action.max_lease_age_millis` (`OSS_SEARCH_SHARD_ACTION_MAX_LEASE_AGE_MILLIS`).
pub const SHARD_ACTION_MAX_LEASE_AGE_MILLIS: LongSetting = LongSetting::new(
    "serverless.search.shard_action.max_lease_age_millis",
    10_000,
    1,
    3_600_000,
    Scope::Node,
    "The oldest owner lease a forwarded shard search is served under, in milliseconds. Read at node start.",
);

/// `serverless.search.shard_action.max_concurrent` (`OSS_SEARCH_SHARD_ACTION_MAX_CONCURRENT`).
pub const SHARD_ACTION_MAX_CONCURRENT: IntSetting = IntSetting::new(
    "serverless.search.shard_action.max_concurrent",
    2,
    1,
    256,
    Scope::Node,
    "Forwarded shard searches a node runs at once. Read at node start.",
);

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[
    QUEUE_SIZE.setting(),
    QUEUE_TENANT_SHARE_PCT.setting(),
    QUEUE_RESERVED_WORKERS.setting(),
    QUEUE_WAIT_MILLIS.setting(),
    SLOTS.setting(),
    SLOTS_FAIR_SHARE_PCT.setting(),
    SLOTS_WAIT_MILLIS.setting(),
    SLOTS_MAX_WAITERS_PCT.setting(),
    SHARD_ACTION_ENABLED.setting(),
    SHARD_ACTION_MAX_LEASE_AGE_MILLIS.setting(),
    SHARD_ACTION_MAX_CONCURRENT.setting(),
];
