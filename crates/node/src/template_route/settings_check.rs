//! The settings of a template, checked when it is stored by the keys a
//! create reads, so a key this node cannot create with fails at the template
//! and not at every create the template matches
//! ([template-settings-at-put](../../../../docs/specs/template-settings-at-put/SPEC.md)).

use oss_coordinator::indices::flat::flatten;
use oss_doc::mapping::json::{Json, parse};
use oss_rest::RestError;

/// Refuses a `template.settings` key a create refuses.
///
/// # Errors
///
/// 501 `unsupported_index_option`, as a create of an index with the key.
pub(super) fn check(body: &[u8]) -> Result<(), RestError> {
    let Ok(parsed) = parse(body) else {
        return Ok(());
    };
    let Some(Json::Obj(members)) = parsed.get("template").and_then(|t| t.get("settings")) else {
        return Ok(());
    };
    // ALLOC: the settings of one template, bounded by its body (at most 1 MiB).
    let settings: Vec<_> = flatten(members)
        .into_iter()
        .filter(|(key, _)| key != "index.number_of_shards" && key != "index.number_of_replicas")
        .collect();
    crate::create_settings::refuse_others(&settings, |key| {
        crate::index_route::is_bucket_key(key) || key == oss_format::ShardMode::SETTING
    })
}
