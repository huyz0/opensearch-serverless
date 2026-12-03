//! Whether this node serves index state management.

use oss_types::settings::{BoolSetting, IntSetting, Scope, Setting};

/// `serverless.ism.enabled`: serve `/_plugins/_ism` and `/_opendistro/_ism`,
/// the stock plugin's routes, natively. On by default, as every plugin is;
/// `OSS_ISM=false` turns it off, and those paths then answer as an unknown route.
pub const ISM_ENABLED: BoolSetting = BoolSetting::new(
    "serverless.ism.enabled",
    true,
    Scope::Node,
    "Serve the index state management plugin's policy routes over document sets in the object \
     store.",
);

/// `serverless.ism.history.enabled`: the runner leaves one document in the
/// history index for each step that changes a managed index's record. Off by
/// default: each is a write through the node's log, and what they cost per
/// step has not been measured on a booted node. `OSS_ISM_HISTORY=true` turns
/// it on.
pub const ISM_HISTORY: BoolSetting = BoolSetting::new(
    "serverless.ism.history.enabled",
    false,
    Scope::Node,
    "Leave a document in the index state management history index for each step that changes a \
     managed index's record.",
);

/// `serverless.ism.action_timeout_millis`: how long one action of a step (a
/// rollover, a delete, a snapshot take, a notification) may take before the
/// step fails and is retried as the policy says. Below the step's claim of
/// ten minutes, so an action never outlives it. Dynamic.
pub const ISM_ACTION_TIMEOUT_MS: IntSetting = IntSetting::new(
    "serverless.ism.action_timeout_millis",
    300_000,
    1_000,
    540_000,
    Scope::Node,
    "How long, in milliseconds, one action of an index state management step may take before \
     the step fails; below the ten minutes a step's claim stands.",
)
.dynamic();

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[
    ISM_ENABLED.setting(),
    ISM_HISTORY.setting(),
    ISM_ACTION_TIMEOUT_MS.setting(),
];
