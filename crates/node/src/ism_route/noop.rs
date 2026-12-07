//! The policy actions that are accepted and skipped at run: they tune cost or
//! recovery order, so skipping them changes no answer and sends no request.

use serde_json::{Map, Value};

/// The actions accepted as skipped while `serverless.ism.actions.accept_noop` is on.
pub(super) const ACTIONS: &[&str] = &["force_merge", "index_priority"];

/// Whether `name` is an action accepted as skipped, with the setting on.
pub(super) fn accepts(name: &str) -> bool {
    ACTIONS.contains(&name) && crate::ism_setting::noop_accepted()
}

/// Checks the keys of a skipped action's body the way the plugin parses them.
///
/// # Errors
///
/// A key the action does not have, or a value that is not a whole number in range.
pub(super) fn check(name: &str, body: &Map<String, Value>) -> Result<(), String> {
    let (key, floor) = match name {
        "force_merge" => ("max_num_segments", 1),
        _ => ("priority", 0),
    };
    if let Some(other) = body.keys().find(|k| k.as_str() != key) {
        return Err(format!("{name} has no [{other}]"));
    }
    match body.get(key) {
        Some(v) if v.as_i64().is_none_or(|n| n < floor) => Err(format!(
            "[{key}] of {name} must be a whole number of {floor} or more"
        )),
        None => Err(format!("{name} needs a [{key}]")),
        Some(_) => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ism_route::policy::checked;

    fn put(action: &str) -> Value {
        serde_json::from_str(&format!(
            r#"{{"policy":{{"default_state":"a","states":[{{"name":"a","actions":[{action}],"transitions":[]}}]}}}}"#
        ))
        .unwrap()
    }

    // docs/specs/ism-noop-actions AC-1, AC-2: both modes of the switch.
    #[test]
    fn force_merge_and_index_priority_follow_the_switch_and_close_never_does() {
        // One test holds both values: the switch is process-wide.
        crate::ism_setting::set_noop_accepted(true);
        for good in [
            r#"{"force_merge":{"max_num_segments":1}}"#,
            r#"{"index_priority":{"priority":50}}"#,
        ] {
            assert!(checked("p", &put(good), 0).is_ok(), "{good}");
        }
        for (bad, word) in [
            (
                r#"{"force_merge":{"max_num_segments":0}}"#,
                "max_num_segments",
            ),
            (
                r#"{"force_merge":{"max_num_segments":"1"}}"#,
                "whole number",
            ),
            (r#"{"force_merge":{}}"#, "needs"),
            (r#"{"force_merge":{"max_num_segments":1,"x":1}}"#, "no [x]"),
            (r#"{"index_priority":{"priority":-1}}"#, "priority"),
            (r#"{"close":{}}"#, "close"),
            (r#"{"open":{}}"#, "open"),
        ] {
            let err = checked("p", &put(bad), 0).unwrap_err();
            assert!(err.contains(word), "{bad}: {err}");
        }
        crate::ism_setting::set_noop_accepted(false);
        for name in [
            r#"{"force_merge":{"max_num_segments":1}}"#,
            r#"{"index_priority":{"priority":1}}"#,
        ] {
            let err = checked("p", &put(name), 0).unwrap_err();
            assert!(err.contains("is not supported"), "{err}");
        }
        crate::ism_setting::set_noop_accepted(true);
    }
}
