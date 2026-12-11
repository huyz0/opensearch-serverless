//! The settings of the query insights a node keeps
//! (`docs/specs/query-insights`).

use oss_types::settings::{BoolSetting, IntSetting, Scope, Setting};

/// `serverless.insights.enabled`: keep the slowest recent searches with their
/// breakdown. Dynamic.
pub const ENABLED: BoolSetting = BoolSetting::new(
    "serverless.insights.enabled",
    true,
    Scope::Node,
    "Keep this node's slowest recent searches, with where their time went, for \
     GET /_insights/top_queries.",
)
.dynamic();

/// `serverless.insights.window_millis`: how long one window of records lasts.
pub const WINDOW_MILLIS: IntSetting = IntSetting::new(
    "serverless.insights.window_millis",
    60_000,
    1_000,
    86_400_000,
    Scope::Node,
    "How long, in milliseconds, one window of query insight records lasts.",
)
.dynamic();

/// `serverless.insights.windows`: closed windows kept beside the current one.
pub const WINDOWS: IntSetting = IntSetting::new(
    "serverless.insights.windows",
    5,
    0,
    12,
    Scope::Node,
    "How many closed windows of query insight records a node keeps beside the current one.",
)
.dynamic();

/// `serverless.insights.top_n_size`: records kept for each metric in a window.
pub const TOP_N_SIZE: IntSetting = IntSetting::new(
    "serverless.insights.top_n_size",
    10,
    1,
    100,
    Scope::Node,
    "How many records a window keeps for each of latency, io and bytes.",
)
.dynamic();

/// `serverless.insights.tracked_tenants`: tenants with a worst-searches list.
pub const TRACKED_TENANTS: IntSetting = IntSetting::new(
    "serverless.insights.tracked_tenants",
    1_000,
    0,
    2_000,
    Scope::Node,
    "How many tenants keep their own worst searches in a window; the tenant whose worst search \
     is the least is dropped for a tenant with a worse one; 0 keeps none.",
)
.dynamic();

/// `serverless.insights.cluster.enabled`: `GET /_insights/top_queries` asks
/// every other node for its records. Dynamic.
pub const CLUSTER_ENABLED: BoolSetting = BoolSetting::new(
    "serverless.insights.cluster.enabled",
    true,
    Scope::Node,
    "Answer GET /_insights/top_queries for the whole cluster, one call to each other node; off \
     answers this node alone.",
)
.dynamic();

/// `serverless.insights.cluster.peer_timeout_millis`: what one peer has to
/// answer.
pub const PEER_TIMEOUT_MILLIS: IntSetting = IntSetting::new(
    "serverless.insights.cluster.peer_timeout_millis",
    3_000,
    100,
    30_000,
    Scope::Node,
    "How long, in milliseconds, one node has to answer a cluster-wide top queries call.",
)
.dynamic();

/// `serverless.insights.cluster.timeout_millis`: what the whole answer may take.
pub const TIMEOUT_MILLIS: IntSetting = IntSetting::new(
    "serverless.insights.cluster.timeout_millis",
    10_000,
    100,
    60_000,
    Scope::Node,
    "How long, in milliseconds, a cluster-wide top queries answer may take before the nodes not \
     yet asked are reported as failed.",
)
.dynamic();

/// `serverless.insights.live.max_tracked`: running searches kept in the live
/// table. Dynamic.
pub const LIVE_MAX_TRACKED: IntSetting = IntSetting::new(
    "serverless.insights.live.max_tracked",
    10_000,
    0,
    100_000,
    Scope::Node,
    "How many running searches a node lists in GET /_insights/live_queries; one past it runs \
     untracked; 0 lists none.",
)
.dynamic();

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[
    ENABLED.setting(),
    WINDOW_MILLIS.setting(),
    WINDOWS.setting(),
    TOP_N_SIZE.setting(),
    TRACKED_TENANTS.setting(),
    CLUSTER_ENABLED.setting(),
    PEER_TIMEOUT_MILLIS.setting(),
    TIMEOUT_MILLIS.setting(),
    LIVE_MAX_TRACKED.setting(),
];
