//! The actions of a trigger: which are due on an ACTIVE alert (throttle
//! aside, every run), the message each renders to, and the seam they are sent
//! through.

use serde_json::{Value, json};

use crate::notifications_route::Notifier;

/// Sends a rendered message to a destination (a notification config id).
pub trait ActionSender: Send + Sync {
    /// Sends `text` to `destination`.
    ///
    /// # Errors
    ///
    /// Why the delivery failed, in a short word or two.
    fn send(&self, destination: &str, text: &str) -> Result<(), String>;
}

impl ActionSender for Notifier {
    fn send(&self, destination: &str, text: &str) -> Result<(), String> {
        let delivery = Notifier::send(self, destination, text);
        if (200..300).contains(&delivery.status_code) {
            Ok(())
        } else {
            Err(delivery.status_text)
        }
    }
}

/// One message to send for an alert's action.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Dispatch {
    pub(super) alert_id: String,
    pub(super) action_id: String,
    pub(super) action_name: String,
    pub(super) destination: String,
    pub(super) text: String,
}

/// The value a dotted path names in `root`; array items by index.
fn lookup<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').try_fold(root, |v, part| match v {
        Value::Array(items) => items.get(part.parse::<usize>().ok()?),
        _ => v.get(part),
    })
}

/// `template` with each `{{path}}` replaced by the value `path` names in
/// `{"ctx": ctx}`; a path that names nothing is empty and a section tag is
/// left as written.
pub(super) fn render(template: &str, ctx: &Value) -> String {
    let root = json!({ "ctx": ctx });
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find("{{") {
        let (head, tail) = rest.split_at(open);
        out.push_str(head);
        let Some(close) = tail.find("}}") else {
            rest = tail;
            break;
        };
        let inner = tail.get(2..close).unwrap_or_default().trim();
        if inner.starts_with(['#', '^', '/', '!', '>']) {
            out.push_str(tail.get(..close.saturating_add(2)).unwrap_or_default());
        } else {
            match lookup(&root, inner) {
                Some(Value::String(s)) => out.push_str(s),
                Some(Value::Null) | None => {}
                Some(other) => out.push_str(&other.to_string()),
            }
        }
        rest = tail.get(close.saturating_add(2)..).unwrap_or_default();
    }
    out.push_str(rest);
    out
}

/// The throttle window of an action in milliseconds, none when it has none.
fn throttle_ms(action: &Value) -> Option<i64> {
    if action["throttle_enabled"].as_bool() != Some(true) {
        return None;
    }
    let value = action["throttle"]["value"].as_i64()?;
    let unit = match action["throttle"]["unit"].as_str() {
        Some("HOURS") => 3_600_000,
        Some("DAYS") => 86_400_000,
        _ => 60_000,
    };
    Some(value.saturating_mul(unit))
}

/// Which kind of alert an action is for: opened in this run, still active
/// from an earlier one, or completed by this run.
const NEW: &str = "NEW";
const DEDUPED: &str = "DEDUPED";
const COMPLETED: &str = "COMPLETED";

/// The kinds of alert a per-alert action acts on: its policy's list, or new
/// and still-active ones.
fn actionable(action: &Value) -> Vec<&str> {
    action["action_execution_policy"]["action_execution_scope"]["per_alert"]["actionable_alerts"]
        .as_array()
        .map_or_else(
            || vec![DEDUPED, NEW],
            |kinds| kinds.iter().filter_map(Value::as_str).collect(),
        )
}

/// Whether `action` is one message a run rather than one an alert.
fn per_execution(action: &Value) -> bool {
    action["action_execution_policy"]["action_execution_scope"]
        .get("per_execution")
        .is_some()
}

/// One action's message for a run, or for one alert of it.
fn dispatch(alert_id: &str, action: &Value, text: String) -> Dispatch {
    Dispatch {
        alert_id: alert_id.to_owned(),
        action_id: action["id"].as_str().unwrap_or_default().to_owned(),
        action_name: action["name"].as_str().unwrap_or_default().to_owned(),
        destination: action["destination_id"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        text,
    }
}

/// What a run changed for the actions: the alerts it holds, `completed` ones
/// it ended, and `execution`, the id the alerts it opened carry.
pub(super) struct Run<'a> {
    pub(super) completed: &'a [Value],
    pub(super) execution: &'a str,
}

/// The trigger of `monitor` with `id`, of any level.
fn trigger_of<'a>(monitor: &'a Value, id: &Value) -> Option<&'a Value> {
    monitor["triggers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| {
            t.get("query_level_trigger")
                .or_else(|| t.get("bucket_level_trigger"))
                .or_else(|| t.get("document_level_trigger"))
                .or_else(|| t.get("chained_alert_trigger"))
        })
        .find(|t| t["id"] == *id)
}

/// The actions due: each alert's `action_execution_results` is stamped with
/// `now` for the per-alert actions that run on an ACTIVE alert. Returns the
/// messages to send and whether any alert changed.
///
/// A per-alert action acts on the kinds of alert its policy lists (new and
/// still-active by default), once the throttle allows; a per-execution one
/// sends a single message a run, with `newAlerts`, `dedupedAlerts`,
/// `completedAlerts` and `currentAlerts` in its context.
pub(super) fn due(
    alerts: &mut [Value],
    monitor: &Value,
    ctx: &Value,
    (now, run): (i64, &Run<'_>),
) -> (Vec<Dispatch>, bool) {
    let mut sends = Vec::new();
    let mut changed = false;
    // Per trigger and action: the alerts of each kind a per-execution action sees.
    let mut grouped: Vec<(Value, [Vec<Value>; 3])> = Vec::new();
    let mut place = |trigger: &Value, kind: usize, alert: &Value| {
        let at = grouped.iter().position(|(t, _)| t == trigger);
        let at = at.unwrap_or_else(|| {
            grouped.push((trigger.clone(), Default::default()));
            grouped.len().saturating_sub(1)
        });
        if let Some((_, kinds)) = grouped.get_mut(at) {
            kinds[kind].push(alert.clone());
        }
    };
    for alert in run.completed {
        if let Some(trigger) = trigger_of(monitor, &alert["trigger_id"]) {
            place(trigger, 2, alert);
        }
    }
    for alert in alerts.iter_mut() {
        if alert["state"] != "ACTIVE" {
            continue;
        }
        let Some(trigger) = trigger_of(monitor, &alert["trigger_id"]) else {
            continue;
        };
        let kind = if alert["execution_id"] == run.execution {
            NEW
        } else {
            DEDUPED
        };
        place(trigger, usize::from(kind == DEDUPED), alert);
        let mut local = ctx.clone();
        local["alert"] = alert.clone();
        local["trigger"] = trigger.clone();
        for action in trigger["actions"].as_array().into_iter().flatten() {
            if per_execution(action) || !actionable(action).contains(&kind) {
                continue;
            }
            let action_id = action["id"].as_str().unwrap_or_default();
            let last = alert["action_execution_results"]
                .as_array()
                .and_then(|r| r.iter().find(|e| e["action_id"] == action_id))
                .and_then(|e| e["last_execution_time"].as_i64());
            // A document's alert acts once, when it opens.
            let for_document = alert["related_doc_ids"]
                .as_array()
                .is_some_and(|ids| !ids.is_empty());
            let held = (for_document && last.is_some())
                || throttle_ms(action)
                    .is_some_and(|window| last.is_some_and(|at| now.saturating_sub(at) < window));
            if held {
                continue;
            }
            let source = action["message_template"]["source"]
                .as_str()
                .unwrap_or_default();
            sends.push(dispatch(
                alert["id"].as_str().unwrap_or_default(),
                action,
                render(source, &local),
            ));
            stamp(alert, action_id, Some(now));
            changed = true;
        }
    }
    for alert in run.completed {
        let Some(trigger) = trigger_of(monitor, &alert["trigger_id"]) else {
            continue;
        };
        let mut local = ctx.clone();
        local["alert"] = alert.clone();
        local["trigger"] = trigger.clone();
        for action in trigger["actions"].as_array().into_iter().flatten() {
            if !per_execution(action) && actionable(action).contains(&COMPLETED) {
                let source = action["message_template"]["source"]
                    .as_str()
                    .unwrap_or_default();
                sends.push(dispatch("", action, render(source, &local)));
            }
        }
    }
    for (trigger, [new, deduped, completed]) in &grouped {
        for action in trigger["actions"].as_array().into_iter().flatten() {
            if !per_execution(action) {
                continue;
            }
            let current: Vec<&Value> = new.iter().chain(deduped).collect();
            let mut local = ctx.clone();
            local["trigger"] = trigger.clone();
            local["newAlerts"] = json!(new);
            local["dedupedAlerts"] = json!(deduped);
            local["completedAlerts"] = json!(completed);
            local["currentAlerts"] = json!(current);
            let source = action["message_template"]["source"]
                .as_str()
                .unwrap_or_default();
            let first = current
                .first()
                .and_then(|a| a["id"].as_str())
                .unwrap_or_default();
            sends.push(dispatch(first, action, render(source, &local)));
        }
    }
    (sends, changed)
}

/// Sets, or clears with `None`, the last run of `action_id` on `alert`.
pub(super) fn stamp(alert: &mut Value, action_id: &str, at: Option<i64>) {
    let Some(list) = alert["action_execution_results"].as_array_mut() else {
        return;
    };
    list.retain(|e| e["action_id"] != action_id);
    if let Some(at) = at {
        list.push(json!({"action_id": action_id, "last_execution_time": at, "throttled_count": 0}));
    }
}

/// Moves the alert `id` to ERROR for a failed action and lets it run again.
pub(super) fn failed(alerts: &mut [Value], send: &Dispatch, why: &str, now: i64) -> bool {
    let Some(alert) = alerts
        .iter_mut()
        .find(|a| a["id"] == send.alert_id.as_str())
    else {
        return false;
    };
    stamp(alert, &send.action_id, None);
    alert["state"] = json!("ERROR");
    alert["error_message"] = json!(format!("Failed running action {}: {why}", send.action_name));
    alert["version"] = json!(alert["version"].as_i64().unwrap_or(0).saturating_add(1));
    alert["last_notification_time"] = json!(now);
    true
}
