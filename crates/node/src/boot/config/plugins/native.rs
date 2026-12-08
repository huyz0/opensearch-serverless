//! `serverless.plugins.native.stuck_action` and `serverless.plugins.native.max_stuck` (were `OSS_PLUGINS_NATIVE_STUCK_ACTION` and `OSS_PLUGINS_NATIVE_MAX_STUCK`).

use crate::plugins::{NativeStuck, StuckAction};
use crate::plugins_native_setting::{NATIVE_MAX_STUCK, NATIVE_STUCK_ACTION};

/// Reads what a native call past its deadline leads to.
pub(super) fn read(or: &impl Fn(&str, &str) -> String) -> Result<NativeStuck, String> {
    let action = NATIVE_STUCK_ACTION
        .parse(&or(
            "OSS_PLUGINS_NATIVE_STUCK_ACTION",
            NATIVE_STUCK_ACTION.default(),
        ))
        .map_err(|e| format!("OSS_PLUGINS_NATIVE_STUCK_ACTION: {e}"))?;
    let max = NATIVE_MAX_STUCK
        .parse(&or(
            "OSS_PLUGINS_NATIVE_MAX_STUCK",
            &NATIVE_MAX_STUCK.default().to_string(),
        ))
        .map_err(|e| format!("OSS_PLUGINS_NATIVE_MAX_STUCK: {e}"))?;
    Ok(NativeStuck {
        action: if action == "exit" {
            StuckAction::Exit
        } else {
            StuckAction::Quarantine
        },
        max_stuck: u32::try_from(max).unwrap_or(1),
    })
}
