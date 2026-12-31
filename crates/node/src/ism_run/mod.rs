//! The index state management runner's decision: given a managed index's
//! record, its policy and the time, what the record becomes and when it next
//! needs evaluating. Pure: it reads nothing and writes nothing, so the
//! schedule that calls it (one derived time per index, no polling) and the
//! actions it will hand work to are separate concerns.

use backend::Backend;
use serde_json::{Value, json};

mod actions;
pub mod backend;
pub(crate) mod cron;
#[cfg(feature = "coordinator")]
pub mod node_backend;
pub mod schedule;
pub mod timed;

/// What one evaluation decided.
#[derive(Debug, PartialEq)]
pub struct Step {
    /// The record after the evaluation; equal to the input when nothing changed.
    pub record: Value,
    /// When the index next needs evaluating, in epoch milliseconds: `None`
    /// when only an outside change (a policy change, a retry) can move it.
    pub next_eval: Option<i64>,
}

/// A policy time value (`30s`, `1d`) in milliseconds; `None` if malformed.
fn millis(value: &Value) -> Option<i64> {
    let text = value.as_str()?;
    let digits = text.chars().take_while(char::is_ascii_digit).count();
    let (number, unit) = text.split_at(digits);
    let n: i64 = number.parse().ok()?;
    let per = match unit {
        "ms" => 1,
        "s" => 1_000,
        "m" => 60_000,
        "h" => 3_600_000,
        "d" => 86_400_000,
        "micros" | "nanos" => return Some(0),
        _ => return None,
    };
    Some(n.saturating_mul(per))
}

/// When a transition's conditions are met: `Some(t)` is the first moment,
/// `None` is "not by any time this record fixes" (a rollover that has not
/// happened; a cron expression with no match; a document count not yet seen).
fn due(conditions: &Value, record: &Value) -> Option<i64> {
    if conditions.is_null() {
        return Some(i64::MIN);
    }
    if let Some(age) = conditions.get("min_index_age").and_then(millis) {
        return record["index_creation_date"]
            .as_i64()
            .map(|c| c.saturating_add(age));
    }
    if let Some(wanted) = conditions.get("min_doc_count").and_then(Value::as_u64) {
        // Met by the count the index's owner last verified (`docs_seen`); no
        // time fixes when it will be, so an unmet one waits for a poke.
        return record["docs_seen"]
            .as_u64()
            .filter(|seen| *seen >= wanted)
            .map(|_| i64::MIN);
    }
    if let Some(cron) = conditions.get("cron") {
        let expression = cron["expression"].as_str()?;
        let zone = cron["timezone"].as_str().unwrap_or("UTC");
        let entered = record["state"]["start_time"].as_i64()?;
        return cron::next_after(expression, zone, entered);
    }
    let age = conditions.get("min_rollover_age").and_then(millis)?;
    record["rolled_over_at"]
        .as_i64()
        .map(|r| r.saturating_add(age))
}

fn state_of<'a>(policy: &'a Value, name: &str) -> Option<&'a Value> {
    policy["states"]
        .as_array()?
        .iter()
        .find(|s| s["name"] == name)
}

/// How long to wait before the retry after `consumed` retries: the action's
/// `retry.delay`, kept, grown by one delay a retry, or doubled a retry.
fn wait(action: &Value, consumed: u64) -> i64 {
    let delay = millis(&action["retry"]["delay"]).unwrap_or(60_000);
    let times = match action["retry"]["backoff"].as_str() {
        Some("constant") => 1,
        Some("linear") => i64::try_from(consumed)
            .unwrap_or(i64::MAX)
            .saturating_add(1),
        _ => 1_i64
            .checked_shl(u32::try_from(consumed).unwrap_or(u32::MAX))
            .unwrap_or(i64::MAX),
    };
    delay.saturating_mul(times)
}

/// How long an action a slot move holds waits before it is asked again.
const MOVE_WAIT_MILLIS: i64 = 60_000;

/// Runs the action at position `at` of the state, once, and records how it went.
fn run_action(record: &Value, action: &Value, at: usize, now: i64, backend: &dyn Backend) -> Step {
    let mut out = record.clone();
    let index = record["index"].as_str().unwrap_or_default();
    let name = action
        .as_object()
        .and_then(|m| {
            m.keys()
                .find(|k| !matches!(k.as_str(), "timeout" | "retry"))
        })
        .map_or("", String::as_str);
    if let Some(pending) = actions::waiting(name, action, record, now) {
        return pending;
    }
    let (step, result) = actions::perform(name, action, index, record, backend);
    if let Err(why) = &result
        && why.ends_with(oss_meta::UNTIL_MOVED)
    {
        // A slot move holds the index: asked again later, spending no retry.
        let mut out = record.clone();
        out["info"] = json!({"message": why});
        return Step {
            record: out,
            next_eval: Some(now.saturating_add(MOVE_WAIT_MILLIS)),
        };
    }
    let failed = result.is_err();
    let (status, message) = match result {
        Ok(m) => ("completed", m),
        Err(m) => ("failed", m),
    };
    // A retry in progress: this action failed before and still has retries.
    let resumed = record["step"]["step_status"] == "failed"
        && record["action"]["failed"] == false
        && record["action"]["index"].as_u64() == u64::try_from(at).ok();
    let consumed = if resumed {
        record["action"]["consumed_retries"].as_u64().unwrap_or(0)
    } else {
        0
    };
    let allowed = action["retry"]["count"].as_u64().unwrap_or(0);
    let retry_at =
        (failed && consumed < allowed).then(|| now.saturating_add(wait(action, consumed)));
    let (spent, last) = match retry_at {
        Some(_) => (consumed.saturating_add(1), json!(now)),
        None if resumed => (consumed, record["action"]["last_retry_time"].clone()),
        None => (consumed, json!(0)),
    };
    let exhausted = failed && retry_at.is_none();
    out["action"] = json!({"name": name, "start_time": now, "index": at, "failed": exhausted,
        "consumed_retries": spent, "last_retry_time": last});
    out["step"] = json!({"name": step, "start_time": now, "step_status": status});
    out["info"] = json!({"message": message});
    out["retry_info"] = json!({"failed": exhausted, "consumed_retries": spent});
    out["failed"] = json!(exhausted);
    if failed {
        return Step {
            record: out,
            next_eval: retry_at,
        };
    }
    out["action_index"] = json!(at.saturating_add(1));
    if name == "delete" {
        // The index is gone: the schedule drops this record.
        out["deleted"] = json!(true);
    }
    Step {
        record: out,
        next_eval: Some(now),
    }
}

/// Forgets what the state had done: the next evaluation starts it afresh.
fn clear_progress(out: &mut Value) {
    out["action"] = Value::Null;
    out["step"] = Value::Null;
    out["action_index"] = Value::Null;
    out["failed"] = json!(false);
    out["retry_info"] = json!({"failed": false, "consumed_retries": 0});
}

/// Takes up what `change_policy` and `retry` recorded on the index, each
/// as one evaluation that asks to run again at once.
fn take_requests(record: &Value, out: &mut Value, now: i64) -> Option<Step> {
    if let Some(change) = record["change_policy"].as_object() {
        let id = change.get("policy_id").and_then(Value::as_str)?;
        out["policy_id"] = json!(id);
        if let Some(state) = change.get("state").and_then(Value::as_str) {
            out["state"] = json!({"name": state, "start_time": now});
        }
        clear_progress(out);
        out["info"] = json!({"message": format!("Successfully changed policy to {id}")});
        out.as_object_mut()?.remove("change_policy");
    } else if record["retry_requested"] == true {
        clear_progress(out);
        if let Some(state) = record["retry_state"].as_str() {
            out["state"] = json!({"name": state, "start_time": now});
        } else if let Some(at) = record["action"]["index"].as_u64() {
            // The failed action runs again, not the ones before it.
            out["action_index"] = json!(at);
        }
        out["info"] = json!({"message": "Retrying the failed step"});
        let map = out.as_object_mut()?;
        map.remove("retry_requested");
        map.remove("retry_state");
    } else {
        return None;
    }
    Some(Step {
        record: out.clone(),
        next_eval: Some(now),
    })
}

/// Evaluates one managed index at `now` (epoch milliseconds).
#[must_use]
pub fn evaluate(record: &Value, policy: &Value, now: i64, backend: &dyn Backend) -> Step {
    let mut out = record.clone();
    if let Some(step) = take_requests(record, &mut out, now) {
        return step;
    }
    let id = record["policy_id"].as_str().unwrap_or_default();
    if record["info"].is_null() {
        out["retry_info"] = json!({"failed": false, "consumed_retries": 0});
        out["info"] = json!({"message": format!("Successfully initialized policy: {id}")});
        return Step {
            record: out,
            next_eval: Some(now),
        };
    }
    let name = record["state"]["name"].as_str().unwrap_or_default();
    let Some(state) = state_of(policy, name) else {
        // The policy has no such state (a changed policy): start its default.
        let default = policy["default_state"]
            .as_str()
            .filter(|d| state_of(policy, d).is_some());
        if let Some(default) = default {
            out["state"] = json!({"name": default, "start_time": now});
            clear_progress(&mut out);
            return Step {
                record: out,
                next_eval: Some(now),
            };
        }
        return Step {
            record: out,
            next_eval: None,
        };
    };
    let actions = state["actions"].as_array().map_or(&[][..], Vec::as_slice);
    let at = usize::try_from(record["action_index"].as_u64().unwrap_or(0)).unwrap_or(usize::MAX);
    if let Some(action) = actions.get(at) {
        return run_action(record, action, at, now, backend);
    }
    let mut earliest: Option<i64> = None;
    for t in state["transitions"].as_array().into_iter().flatten() {
        match due(&t["conditions"], record) {
            Some(at) if at <= now => {
                let target = t["state_name"].as_str().unwrap_or_default();
                out["state"] = json!({"name": target, "start_time": now});
                out["action"] = Value::Null;
                out["step"] = Value::Null;
                out["action_index"] = Value::Null;
                out["info"] = json!({"message": format!("Transitioning to {target} [index={}]", record["index"].as_str().unwrap_or_default())});
                return Step {
                    record: out,
                    next_eval: Some(now),
                };
            }
            Some(at) => earliest = Some(earliest.map_or(at, |e| e.min(at))),
            None => {}
        }
    }
    let started = record["action"]["start_time"].as_i64().unwrap_or(now);
    out["action"] = json!({"name": "transition", "start_time": started, "index": -1,
        "failed": false, "consumed_retries": 0, "last_retry_time": 0});
    out["step"] = json!({"name": "attempt_transition_step", "start_time": started,
        "step_status": "condition_not_met"});
    out["info"] = json!({"message": format!("Evaluating transition conditions [index={}]", record["index"].as_str().unwrap_or_default())});
    Step {
        record: out,
        next_eval: earliest,
    }
}

#[cfg(test)]
mod action_tests;
#[cfg(test)]
mod schedule_fence_tests;
#[cfg(test)]
mod schedule_tests;
#[cfg(test)]
mod tests;
