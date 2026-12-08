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

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[
    PLUGIN_MAX_REQUEST_BYTES.setting(),
    PLUGIN_TIMEOUT_MILLIS.setting(),
    ALERTING_BACKUP_GRACE_MILLIS.setting(),
    EXTENSIONS_REPLAY_FUEL_FACTOR.setting(),
    SCRIPT_CACHE_TTL_SECONDS.setting(),
];
