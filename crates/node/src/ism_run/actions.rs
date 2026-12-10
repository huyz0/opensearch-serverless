//! What each action asks of the backend, and what it leaves in the record.

use serde_json::{Value, json};

use super::backend::Backend;
use super::{Step, millis};

/// Runs `action` (named `name`) on `index` and returns the step it took and
/// how it went: the success message, or the reason it failed.
pub(super) fn perform(
    name: &str,
    action: &Value,
    index: &str,
    record: &Value,
    backend: &dyn Backend,
) -> (&'static str, Result<String, String>) {
    match name {
        "read_only" => (
            "set_read_only",
            backend
                .set_read_only(index, true)
                .map(|()| format!("Successfully set index to read-only [index={index}]")),
        ),
        "read_write" => (
            "set_read_write",
            backend
                .set_read_only(index, false)
                .map(|()| format!("Successfully set index to read-write [index={index}]")),
        ),
        "close" => (
            "attempt_close",
            backend
                .set_closed(index, true)
                .map(|()| format!("Successfully closed index [index={index}]")),
        ),
        "open" => (
            "attempt_open",
            backend
                .set_closed(index, false)
                .map(|()| format!("Successfully opened index [index={index}]")),
        ),
        "delete" => (
            "attempt_delete",
            backend
                .delete(index)
                .map(|()| format!("Successfully deleted index [index={index}]")),
        ),
        "replica_count" => (
            "attempt_set_replica_count",
            replicas(action, index, backend),
        ),
        "rollover" => (
            "attempt_rollover_step",
            backend
                .rollover(index)
                .map(|()| format!("Successfully rolled over index [index={index}]")),
        ),
        "snapshot" => (
            "attempt_snapshot_step",
            snapshot(action, index, record, backend),
        ),
        "alias" => ("attempt_alias", aliases(action, index, backend)),
        // Tunes cost or recovery order only: skipped, with no backend call.
        "force_merge" => (
            "attempt_force_merge",
            Ok(format!(
                "Skipped force_merge: it has no effect on this node [index={index}]"
            )),
        ),
        "index_priority" => (
            "attempt_set_index_priority",
            Ok(format!(
                "Skipped index_priority: it has no effect on this node [index={index}]"
            )),
        ),
        "allocation" => (
            "attempt_allocation",
            Ok(format!(
                "Skipped allocation: it has no effect on this node [index={index}]"
            )),
        ),
        "notification" => ("attempt_notification", notification(action, index, backend)),
        _ => (
            "",
            Err(format!("action [{name}] cannot run on this node yet")),
        ),
    }
}

fn replicas(action: &Value, index: &str, backend: &dyn Backend) -> Result<String, String> {
    let n = action["replica_count"]["number_of_replicas"]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| "the action has no number_of_replicas".to_owned())?;
    backend
        .set_replicas(index, n)
        .map(|()| format!("Successfully updated number_of_replicas to {n} [index={index}]"))
}

/// The aliases an `add` or `remove` entry names: `alias` or `aliases`.
fn alias_names(entry: &Value) -> Vec<&str> {
    let mut names: Vec<&str> = entry["alias"].as_str().into_iter().collect();
    if let Some(list) = entry["aliases"].as_array() {
        names.extend(list.iter().filter_map(Value::as_str));
    }
    names
}

fn aliases(action: &Value, index: &str, backend: &dyn Backend) -> Result<String, String> {
    let entries = action["alias"]["actions"]
        .as_array()
        .filter(|a| !a.is_empty())
        .ok_or_else(|| "the action has no alias actions".to_owned())?;
    for entry in entries {
        let (add, body) = match (entry.get("add"), entry.get("remove")) {
            (Some(body), None) => (true, body),
            (None, Some(body)) => (false, body),
            _ => return Err("an alias action is an add or a remove".to_owned()),
        };
        let write = body["is_write_index"].as_bool();
        let names = alias_names(body);
        if names.is_empty() {
            return Err("an alias action names no alias".to_owned());
        }
        for name in names {
            backend.set_alias(index, add, name, write)?;
        }
    }
    Ok(format!("Successfully updated aliases [index={index}]"))
}

fn notification(action: &Value, index: &str, backend: &dyn Backend) -> Result<String, String> {
    let body = &action["notification"];
    let channel = body["channel"]["id"]
        .as_str()
        .filter(|c| !c.is_empty())
        .ok_or_else(|| "the action has no channel id".to_owned())?;
    // The one variable of the plugin's template a serverless node fills in.
    let text = body["message_template"]["source"]
        .as_str()
        .unwrap_or("Notification")
        .replace("{{ctx.index}}", index);
    backend
        .notify(channel, &text)
        .map(|()| format!("Successfully sent notification [index={index}]"))
}

/// When a rollover's `min_index_age` is not yet reached: the record says
/// so and the next evaluation is the moment it is, with nothing asked of the
/// backend until then.
pub(super) fn waiting(name: &str, action: &Value, record: &Value, now: i64) -> Option<Step> {
    if name != "rollover" {
        return None;
    }
    let age = millis(&action["rollover"]["min_index_age"])?;
    let due = record["index_creation_date"].as_i64()?.saturating_add(age);
    if due <= now {
        return None;
    }
    let index = record["index"].as_str().unwrap_or_default();
    let mut out = record.clone();
    let started = record["step"]["start_time"].as_i64().unwrap_or(now);
    out["step"] = json!({"name": "attempt_rollover_step", "start_time": started,
        "step_status": "condition_not_met"});
    out["info"] = json!({"message": format!("Pending rollover of index [index={index}]")});
    Some(Step {
        record: out,
        next_eval: Some(due),
    })
}

/// The snapshot is named for the state's entry time, so a retry asks for
/// the same name and finds it already taken.
fn snapshot(
    action: &Value,
    index: &str,
    record: &Value,
    backend: &dyn Backend,
) -> Result<String, String> {
    let body = &action["snapshot"];
    let repository = body["repository"]
        .as_str()
        .ok_or_else(|| "the action has no repository".to_owned())?;
    let prefix = body["snapshot"]
        .as_str()
        .ok_or_else(|| "the action has no snapshot name".to_owned())?;
    let entered = record["state"]["start_time"].as_i64().unwrap_or(0);
    let name = format!("{prefix}-{entered}");
    backend
        .snapshot(index, repository, &name)
        .map(|()| format!("Successfully started snapshot [index={index}, snapshot={name}]"))
}
