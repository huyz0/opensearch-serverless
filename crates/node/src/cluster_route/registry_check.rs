//! The check an update's settings pass against this node's registry: a
//! refused value refuses the update, and a key nothing on this node reads
//! is named in a warning.

use oss_coordinator::cluster::settings::{
    BUCKET_KEY, CHECKPOINT_KEY, REFRESH_VISIBILITY_KEY, REPLICATION_KEY, SEGMENT_PLACEMENT_KEY,
    Setting, TAIL_OVERLAY_KEY,
};
use oss_rest::RestError;
use oss_types::settings::Registry;

use super::{admin_only_key, is_awareness};
use crate::route_util::refuse;

/// The keys the register holds that the Java shell reads and this node's
/// registry does not define: checked by the coordinator, never warned of.
const SHELL_KEYS: &[&str] = &[
    BUCKET_KEY,
    SEGMENT_PLACEMENT_KEY,
    TAIL_OVERLAY_KEY,
    REFRESH_VISIBILITY_KEY,
    REPLICATION_KEY,
    CHECKPOINT_KEY,
];

/// Whether `key` names a replication remote's store, which the remote check reads.
fn is_remote_store(key: &str) -> bool {
    key.strip_prefix("cluster.remote.")
        .and_then(|rest| rest.split_once('.'))
        .is_some_and(|(alias, field)| !alias.is_empty() && field.starts_with("store"))
}

/// Checks the settings an update sets against `registry`: a value a
/// registered setting refuses, and any `index.serverless.` key, refuse the
/// update; a key that nothing on this node reads is named in a warning.
pub(super) fn registry_check(
    registry: &Registry,
    plugin: Option<&crate::plugin_gates::settings::PluginSettings>,
    settings: &[Setting],
    warnings: &mut Vec<String>,
) -> Result<(), RestError> {
    for (key, value) in settings {
        // Whether a setting may change while a node runs is not judged here:
        // the register is read by Java nodes too, which follow keys this
        // node reads once at boot.
        let known = registry
            .get(key)
            .or_else(|| plugin.and_then(|p| p.get(key)));
        let refused = match known {
            Some(setting) => value
                .as_deref()
                .and_then(|v| setting.check(v).err())
                .map(|e| e.message)
                .or_else(|| crate::settings::clusters::refusal(key, value.as_deref())),
            None if key.starts_with(oss_types::settings::INDEX_PREFIX) => registry
                .check_update(key, value.as_deref())
                .err()
                .map(|e| e.message),
            None => crate::cluster_plugin_keys::refusal(key, value.as_deref())
                .or_else(|| crate::copy_tuning::refusal(key, value.as_deref()))
                .or_else(|| crate::disk_class::refusal(key, value.as_deref())),
        };
        if let Some(message) = refused {
            // ALLOC: error path; the refusal's words.
            return Err(refuse(400, "illegal_argument_exception", message));
        }
        if known.is_some() || key.starts_with(oss_types::settings::INDEX_PREFIX) {
            continue;
        }
        if value.is_some()
            && !SHELL_KEYS.contains(&key.as_str())
            && !crate::copy_tuning::KEYS.contains(&key.as_str())
            && !crate::disk_class::KEYS.contains(&key.as_str())
            && !is_awareness(key)
            && !is_remote_store(key)
            && key != oss_coordinator::auto_create::KEY
            && !admin_only_key(key)
        {
            // ALLOC: one message a key nothing reads, bounded by the body.
            warnings.push(format!(
                "[{key}] is stored and not read by this node: it is not a setting this node defines"
            ));
        }
    }
    Ok(())
}
