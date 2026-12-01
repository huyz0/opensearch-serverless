//! What a native plugin call that outlives its deadline leads to.

use oss_types::settings::{ChoiceSetting, IntSetting, Scope, Setting};

/// `serverless.plugins.native.stuck_action`: `quarantine` (the default)
/// leaves a stuck call's thread running and counts it; `exit` drains the node
/// and ends it with status 3 for its supervisor to restart.
pub const NATIVE_STUCK_ACTION: ChoiceSetting = ChoiceSetting::new(
    "serverless.plugins.native.stuck_action",
    "quarantine",
    &["quarantine", "exit"],
    Scope::Node,
    "What a native plugin call past its deadline leads to: quarantine (leave the thread and count it) or exit (drain the node and end it).",
);

/// `serverless.plugins.native.max_stuck`: the stuck calls, across the node's
/// native libraries, after which `quarantine` acts as `exit`.
pub const NATIVE_MAX_STUCK: IntSetting = IntSetting::new(
    "serverless.plugins.native.max_stuck",
    4,
    1,
    1024,
    Scope::Node,
    "The stuck native plugin calls whose threads a node keeps before it drains and ends as exit does.",
);

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[NATIVE_STUCK_ACTION.setting(), NATIVE_MAX_STUCK.setting()];
