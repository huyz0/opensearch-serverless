//! Whether this node serves anomaly detection.

use oss_types::settings::{BoolSetting, IntSetting, Scope, Setting};

/// `serverless.ad.enabled`: serve `/_plugins/_anomaly_detection` and
/// `/_opendistro/_anomaly_detection`, the stock plugin's detector routes,
/// natively. Default `true`, as for every plugin; with it off those paths go
/// to a plugin upstream when one is configured, else answer as an unknown
/// route.
pub const AD_ENABLED: BoolSetting = BoolSetting::new(
    "serverless.ad.enabled",
    true,
    Scope::Node,
    "Serve the anomaly detection plugin's detector routes over document sets in the object store.",
);

/// `serverless.ad.checkpoint_interval_ms`: how often a running detector saves
/// its model.
pub const AD_CHECKPOINT_INTERVAL_MS: IntSetting = IntSetting::new(
    "serverless.ad.checkpoint_interval_ms",
    600_000,
    1_000,
    86_400_000,
    Scope::Node,
    "Milliseconds between a running anomaly detector's model checkpoints.",
);

/// `serverless.ad.max_skew_ms`: the clock skew a detector run tolerates.
pub const AD_MAX_SKEW_MS: IntSetting = IntSetting::new(
    "serverless.ad.max_skew_ms",
    5_000,
    0,
    60_000,
    Scope::Node,
    "Milliseconds of clock skew an anomaly detector run tolerates between nodes.",
);

/// `serverless.ad.visibility_lag_ms`: how far behind now a detector reads, so
/// recent writes are visible.
pub const AD_VISIBILITY_LAG_MS: IntSetting = IntSetting::new(
    "serverless.ad.visibility_lag_ms",
    2_000,
    0,
    60_000,
    Scope::Node,
    "Milliseconds an anomaly detector reads behind now so recent writes are visible.",
);

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[
    AD_ENABLED.setting(),
    AD_CHECKPOINT_INTERVAL_MS.setting(),
    AD_MAX_SKEW_MS.setting(),
    AD_VISIBILITY_LAG_MS.setting(),
];
