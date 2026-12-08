//! The bounds the plugin host, alerting, the script cache and the analyzer
//! extension runtime run under, read from the cluster register at start.

use oss_types::settings::{IntSetting, LongSetting, Scope, Setting};

/// `serverless.plugins.max_request_bytes`: the largest body forwarded to a
/// plugin upstream or handed to a plugin.
pub const PLUGIN_MAX_REQUEST_BYTES: LongSetting = LongSetting::new(
    "serverless.plugins.max_request_bytes",
    10 << 20,
    1,
    1 << 40,
    Scope::Node,
    "The largest request body forwarded to a plugin; a larger one is refused with 413.",
);

/// `serverless.plugins.timeout_millis`: how long one plugin call may run.
pub const PLUGIN_TIMEOUT_MILLIS: IntSetting = IntSetting::new(
    "serverless.plugins.timeout_millis",
    30_000,
    1,
    3_600_000,
    Scope::Node,
    "Milliseconds one call to a plugin or plugin upstream may take before it is cut off.",
);

/// `serverless.alerting.backup_grace_millis`: how long a backup owner waits
/// before it runs a monitor whose primary has not.
pub const ALERTING_BACKUP_GRACE_MILLIS: IntSetting = IntSetting::new(
    "serverless.alerting.backup_grace_millis",
    10_000,
    0,
    600_000,
    Scope::Node,
    "Milliseconds a backup node waits for a monitor's primary before it runs the monitor.",
);

/// `serverless.extensions.replay_fuel_factor`: the multiple of a call's fuel
/// that a replay may spend.
pub const EXTENSIONS_REPLAY_FUEL_FACTOR: IntSetting = IntSetting::new(
    "serverless.extensions.replay_fuel_factor",
    16,
    1,
    1_024,
    Scope::Node,
    "The multiple of a call's fuel an analyzer extension replay may spend.",
);

/// `serverless.scripting.cache_ttl_seconds`: how long a compiled stored
/// script is used before its source is read again.
pub const SCRIPT_CACHE_TTL_SECONDS: IntSetting = IntSetting::new(
    "serverless.scripting.cache_ttl_seconds",
    10,
    1,
    3_600,
    Scope::Node,
    "Seconds a cached stored script is used before its source is read again.",
);

/// `serverless.knn.training_mb`: the megabytes the `training` pool may hold.
pub const KNN_TRAINING_MB: IntSetting = IntSetting::new(
    "serverless.knn.training_mb",
    256,
    0,
    65_536,
    Scope::Node,
    "Megabytes the k-NN training pool may hold, at most a quarter of the page cache; 0 reserves none.",
);

/// `serverless.knn.models_mb`: the megabytes the `knn_models` pool may hold.
pub const KNN_MODELS_MB: IntSetting = IntSetting::new(
    "serverless.knn.models_mb",
    256,
    0,
    65_536,
    Scope::Node,
    "Megabytes the trained k-NN model pool may hold, at most a quarter of what the page cache has left; 0 reserves none.",
);

/// `serverless.ml.models_percent`: the page cache share local ML models take.
pub const ML_MODELS_PERCENT: IntSetting = IntSetting::new(
    "serverless.ml.models_percent",
    0,
    0,
    20,
    Scope::Node,
    "Percent of the page cache the local ML model pool takes; 0 reserves none.",
);

/// `serverless.ml.agent.max_steps`: the most tools one agent lists.
pub const ML_AGENT_MAX_STEPS: IntSetting = IntSetting::new(
    "serverless.ml.agent.max_steps",
    10,
    1,
    1_000,
    Scope::Node,
    "The most tools one ML agent lists.",
);

/// `serverless.ml.agent.max_calls`: the most calls a whole agent run makes.
pub const ML_AGENT_MAX_CALLS: IntSetting = IntSetting::new(
    "serverless.ml.agent.max_calls",
    20,
    1,
    100_000,
    Scope::Node,
    "The most model, search and agent-tool calls one ML agent run makes.",
);

/// `serverless.ml.agent.max_tokens`: the most tokens a whole agent run passes.
pub const ML_AGENT_MAX_TOKENS: LongSetting = LongSetting::new(
    "serverless.ml.agent.max_tokens",
    100_000,
    1,
    1 << 40,
    Scope::Node,
    "The most tokens one ML agent run passes to and from its models.",
);

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[
    KNN_TRAINING_MB.setting(),
    KNN_MODELS_MB.setting(),
    ML_MODELS_PERCENT.setting(),
    ML_AGENT_MAX_STEPS.setting(),
    ML_AGENT_MAX_CALLS.setting(),
    ML_AGENT_MAX_TOKENS.setting(),
    PLUGIN_MAX_REQUEST_BYTES.setting(),
    PLUGIN_TIMEOUT_MILLIS.setting(),
    ALERTING_BACKUP_GRACE_MILLIS.setting(),
    EXTENSIONS_REPLAY_FUEL_FACTOR.setting(),
    SCRIPT_CACHE_TTL_SECONDS.setting(),
];
