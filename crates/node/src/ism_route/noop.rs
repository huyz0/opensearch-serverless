//! The policy actions that are accepted and skipped at run: they tune cost or
//! recovery order, so skipping them changes no answer and sends no request.

use serde_json::{Map, Value};

/// The actions accepted as skipped while `serverless.ism.actions.accept_noop` is on.
pub(super) const ACTIONS: &[&str] = &["force_merge", "index_priority", "allocation"];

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
    if name == "allocation" {
        return allocation(body);
    }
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

/// An allocation action as the plugin parses it: `require`, `include` and `exclude` maps (at
/// least one not empty) and a boolean `wait_for`; there is no node placement here to change.
fn allocation(body: &Map<String, Value>) -> Result<(), String> {
    let mut any = false;
    for (key, value) in body {
        match (key.as_str(), value) {
            ("require" | "include" | "exclude", Value::Object(m)) => any |= !m.is_empty(),
            ("require" | "include" | "exclude", _) => {
                return Err(format!("[{key}] of allocation must be an object"));
            }
            ("wait_for", Value::Bool(_)) => {}
            ("wait_for", other) => {
                return Err(format!(
                    "Failed to parse value [{other}] as only [true] or [false] are allowed."
                ));
            }
            _ => return Err(format!("Invalid field: [{key}] found in AllocationAction.")),
        }
    }
    if any {
        Ok(())
    } else {
        Err("At least one allocation parameter need to be specified.".to_owned())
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
    fn force_merge_and_index_priority_follow_the_switch() {
        // One test holds both values: the switch is process-wide.
        crate::ism_setting::set_noop_accepted(true);
        for good in [
            r#"{"force_merge":{"max_num_segments":1}}"#,
            r#"{"index_priority":{"priority":50}}"#,
            r#"{"allocation":{"require":{"box":"hot"}}}"#,
            r#"{"allocation":{"include":{"a":"b"},"exclude":{"c":1},"wait_for":true}}"#,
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
            (r#"{"allocation":{}}"#, "At least one allocation"),
            (r#"{"allocation":{"wait_for":true}}"#, "At least one"),
            (r#"{"allocation":{"require":{}}}"#, "At least one"),
            (
                r#"{"allocation":{"require":{"a":"b"},"wait_for":"x"}}"#,
                "only [true] or [false]",
            ),
            (r#"{"allocation":{"require":"a"}}"#, "must be an object"),
            (r#"{"allocation":{"foo":{}}}"#, "Invalid field: [foo]"),
        ] {
            let err = checked("p", &put(bad), 0).unwrap_err();
            assert!(err.contains(word), "{bad}: {err}");
        }
        crate::ism_setting::set_noop_accepted(false);
        for name in [
            r#"{"force_merge":{"max_num_segments":1}}"#,
            r#"{"index_priority":{"priority":1}}"#,
            r#"{"allocation":{"require":{"a":"b"}}}"#,
        ] {
            let err = checked("p", &put(name), 0).unwrap_err();
            assert!(err.contains("is not supported"), "{err}");
        }
        crate::ism_setting::set_noop_accepted(true);
    }

    // docs/specs/index-close-open AC-7: close and open follow their own switch and take no keys.
    #[test]
    fn close_and_open_follow_their_own_switch_and_take_no_keys() {
        crate::ism_setting::set_close_open_accepted(true);
        for good in [r#"{"close":{}}"#, r#"{"open":{}}"#] {
            assert!(checked("p", &put(good), 0).is_ok(), "{good}");
        }
        for (bad, word) in [
            (r#"{"close":{"x":1}}"#, "close has no [x]"),
            (r#"{"open":{"x":1}}"#, "open has no [x]"),
        ] {
            let err = checked("p", &put(bad), 0).unwrap_err();
            assert!(err.contains(word), "{bad}: {err}");
        }
        crate::ism_setting::set_close_open_accepted(false);
        for name in [r#"{"close":{}}"#, r#"{"open":{}}"#] {
            let err = checked("p", &put(name), 0).unwrap_err();
            assert!(err.contains("serverless.ism.actions.close_open"), "{err}");
        }
        crate::ism_setting::set_close_open_accepted(true);
    }
}
