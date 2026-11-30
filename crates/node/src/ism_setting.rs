//! Whether this node serves index state management.

use oss_types::settings::{BoolSetting, Scope, Setting};

/// `serverless.ism.enabled`: serve `/_plugins/_ism` and `/_opendistro/_ism`,
/// the stock plugin's routes, natively. On by default, as every plugin is;
/// `OSS_ISM=false` turns it off, and those paths then go to a plugin upstream
/// when one is configured, else answer as an unknown route.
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

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[ISM_ENABLED.setting(), ISM_HISTORY.setting()];
