//! A monitor's alerts as the plugin's API shows them, and the moves a run and
//! an acknowledge make: a triggered trigger opens an ACTIVE alert (ERROR when
//! its condition failed), a trigger that clears completes it, an acknowledge
//! moves ACTIVE to ACKNOWLEDGED.

use std::collections::BTreeMap;

use oss_meta::new_id;
use serde_json::{Value, json};

/// The alert document's schema version, as the plugin writes it.
const SCHEMA_VERSION: i64 = 6;

/// The most alerts a monitor's set holds before new document alerts wait.
const MAX_DOC_ALERTS: usize = 1000;

/// One trigger's outcome in a run.
pub(super) struct Outcome<'a> {
    pub(super) id: &'a str,
    pub(super) name: &'a str,
    pub(super) severity: &'a str,
    pub(super) triggered: bool,
    pub(super) error: Option<&'a str>,
    /// The bucket a bucket-level trigger's alert is for: its key name and
    /// the `agg_alert_content` shown with the alert.
    pub(super) bucket: Option<(&'a str, Value)>,
    /// The document a document-level trigger's alert is for: its id and the
    /// id of its finding.
    pub(super) doc: Option<(&'a str, String)>,
    /// The run could not decide this trigger: its alerts stay as they are.
    pub(super) keep: bool,
}

/// The monitor a run or an acknowledge is for.
pub(super) struct Subject<'a> {
    pub(super) id: &'a str,
    pub(super) name: &'a str,
    pub(super) version: i64,
}

/// The alerts of a stored set: its `alerts` array, none for an empty set.
pub(super) fn parse(set: &[u8]) -> Result<Vec<Value>, String> {
    if set.is_empty() {
        return Ok(Vec::new());
    }
    let mut doc: Value = serde_json::from_slice(set).map_err(|e| e.to_string())?;
    match doc["alerts"].take() {
        Value::Array(items) => Ok(items),
        _ => Err("an alert set holds an alerts array".to_owned()),
    }
}

/// The highest `_seq_no` a document-level monitor has matched, by
/// `index/shard`, as the set holds it.
pub(super) fn checkpoint(set: &[u8]) -> BTreeMap<String, i64> {
    serde_json::from_slice::<Value>(set)
        .ok()
        .and_then(|doc| doc["checkpoint"].as_object().cloned())
        .map(|m| {
            m.into_iter()
                .filter_map(|(k, v)| v.as_i64().map(|n| (k, n)))
                .collect()
        })
        .unwrap_or_default()
}

/// The comments of a stored set: its `comments` array, none for an empty set.
pub(super) fn comments(set: &[u8]) -> Vec<Value> {
    serde_json::from_slice::<Value>(set)
        .ok()
        .and_then(|mut doc| match doc["comments"].take() {
            Value::Array(items) => Some(items),
            _ => None,
        })
        .unwrap_or_default()
}

/// The set's stored form, keeping the checkpoint and the comments `current` holds.
pub(super) fn write(current: &[u8], alerts: Vec<Value>) -> Vec<u8> {
    write_with(current, alerts, &checkpoint(current))
}

/// The set's stored form with `checkpoint`, keeping the comments `current` holds.
pub(super) fn write_with(
    current: &[u8],
    alerts: Vec<Value>,
    checkpoint: &BTreeMap<String, i64>,
) -> Vec<u8> {
    write_all(alerts, checkpoint, &comments(current))
}

/// The set's stored form with `alerts`, `checkpoint` and `comments`.
pub(super) fn write_all(
    alerts: Vec<Value>,
    checkpoint: &BTreeMap<String, i64>,
    comments: &[Value],
) -> Vec<u8> {
    let mut doc = json!({"alerts": alerts});
    if !checkpoint.is_empty() {
        doc["checkpoint"] = json!(checkpoint);
    }
    if !comments.is_empty() {
        doc["comments"] = json!(comments);
    }
    doc.to_string().into_bytes()
}

/// A new alert's id for the set of `owner`: the owner's id leads, so a
/// comment on the alert finds its set without a scan.
pub(super) fn alert_id(owner: &str) -> String {
    format!("{owner}.{}", new_id().unwrap_or_default())
}

fn opened(subject: &Subject<'_>, t: &Outcome<'_>, now: i64, execution: &str) -> Value {
    let mut alert = json!({
        "id": alert_id(subject.id),
        "version": 1,
        "monitor_id": subject.id,
        "workflow_id": "",
        "workflow_name": "",
        "associated_alert_ids": [],
        "schema_version": SCHEMA_VERSION,
        "monitor_version": subject.version,
        "monitor_name": subject.name,
        "execution_id": execution,
        "trigger_id": t.id,
        "trigger_name": t.name,
        "finding_ids": [],
        "related_doc_ids": [],
        "state": if t.error.is_some() { "ERROR" } else { "ACTIVE" },
        "error_message": t.error,
        "alert_history": [],
        "severity": t.severity,
        "action_execution_results": [],
        "start_time": now,
        "last_notification_time": now,
        "end_time": null,
        "acknowledged_time": null,
    });
    if let Some((_, content)) = &t.bucket {
        alert["agg_alert_content"] = content.clone();
    }
    if let Some((doc, finding)) = &t.doc {
        alert["related_doc_ids"] = json!([doc]);
        alert["finding_ids"] = json!([finding]);
    }
    alert
}

/// Whether `alert` is the one `t` is about: its trigger, and its bucket when
/// the trigger is a bucket-level one.
fn is_for(alert: &Value, t: &Outcome<'_>) -> bool {
    alert["trigger_id"] == t.id
        && t.doc
            .as_ref()
            .is_none_or(|(doc, _)| alert["related_doc_ids"][0] == *doc)
        && t.bucket
            .as_ref()
            .is_none_or(|(key, _)| alert["agg_alert_content"]["bucket_keys"][0] == *key)
}

/// The set after a run, or `None` when the run changes nothing.
pub(super) fn after_run(
    current: &[Value],
    subject: &Subject<'_>,
    outcomes: &[Outcome<'_>],
    now: i64,
    execution: &str,
) -> Option<Vec<Value>> {
    let mut next = Vec::new();
    let mut changed = false;
    let mut carried = 0_usize;
    for t in outcomes.iter().filter(|t| t.keep) {
        for old in current.iter().filter(|a| a["trigger_id"] == t.id) {
            next.push(old.clone());
            carried = carried.saturating_add(1);
        }
    }
    for t in outcomes.iter().filter(|t| !t.keep) {
        let existing = current.iter().find(|a| is_for(a, t));
        if t.doc.is_some() {
            // A document is judged once: its alert stays until acknowledged
            // and is already carried by the trigger's `keep` outcome.
            if existing.is_none() && t.triggered && next.len() < MAX_DOC_ALERTS {
                next.push(opened(subject, t, now, execution));
                changed = true;
            }
            continue;
        }
        match (existing, t.triggered) {
            (None, true) => {
                next.push(opened(subject, t, now, execution));
                changed = true;
            }
            (Some(old), true) => {
                let (state, error) = (
                    old["state"].as_str().unwrap_or(""),
                    old["error_message"].as_str(),
                );
                let (want_state, want_error) = if t.error.is_some() {
                    ("ERROR", t.error)
                } else if state == "ERROR" {
                    ("ACTIVE", None)
                } else {
                    (state, None)
                };
                carried = carried.saturating_add(1);
                if want_state == state && want_error == error {
                    next.push(old.clone());
                } else {
                    let mut a = old.clone();
                    a["state"] = json!(want_state);
                    a["error_message"] = json!(want_error);
                    a["version"] = json!(old["version"].as_i64().unwrap_or(0).saturating_add(1));
                    a["last_notification_time"] = json!(now);
                    next.push(a);
                    changed = true;
                }
            }
            // A trigger that cleared completes its alert.
            (Some(_), false) => {
                carried = carried.saturating_add(1);
                changed = true;
            }
            (None, false) => {}
        }
    }
    // An alert no outcome carries (a trigger the monitor no longer has, or a
    // bucket that stopped matching) is completed.
    if carried != current.len() {
        changed = true;
    }
    changed.then_some(next)
}

/// What an acknowledge of `ids` did to `current`.
pub(super) struct Acknowledged {
    pub(super) alerts: Vec<Value>,
    pub(super) success: Vec<String>,
    pub(super) failed: Vec<(String, String)>,
    pub(super) changed: bool,
}

pub(super) fn acknowledge(current: &[Value], ids: &[String], now: i64) -> Acknowledged {
    let mut out = Acknowledged {
        alerts: current.to_vec(),
        success: Vec::new(),
        failed: Vec::new(),
        changed: false,
    };
    for id in ids {
        match out.alerts.iter_mut().find(|a| a["id"] == id.as_str()) {
            None => out.failed.push((
                id.clone(),
                // ALLOC: error path; one message.
                format!("Alert: {id} does not exist (it may have already completed)."),
            )),
            Some(a) => match a["state"].as_str() {
                Some("ACKNOWLEDGED") => out.failed.push((
                    id.clone(),
                    "Alert has already been acknowledged.".to_owned(),
                )),
                Some("ACTIVE") => {
                    a["state"] = json!("ACKNOWLEDGED");
                    a["acknowledged_time"] = json!(now);
                    a["version"] = json!(a["version"].as_i64().unwrap_or(0).saturating_add(1));
                    out.success.push(id.clone());
                    out.changed = true;
                }
                _ => out
                    .failed
                    .push((id.clone(), "Alert is not in the ACTIVE state.".to_owned())),
            },
        }
    }
    out
}

/// The alerts of `before` that `after` no longer holds, as completed.
pub(super) fn completed(before: &[Value], after: &[Value], now: i64, tenant: &str) -> Vec<Value> {
    before
        .iter()
        .filter(|a| !after.iter().any(|n| n["id"] == a["id"]))
        .map(|a| {
            let mut done = a.clone();
            done["state"] = json!("COMPLETED");
            done["end_time"] = json!(now);
            done["tenant"] = json!(tenant);
            done
        })
        .collect()
}

/// A completed alert as a history document, its id the alert's.
pub(super) fn history_doc(alert: &Value) -> oss_ext::doc_sink::Doc {
    oss_ext::doc_sink::Doc {
        id: alert["id"].as_str().map(str::to_owned),
        source: alert.to_string().into_bytes(),
    }
}
