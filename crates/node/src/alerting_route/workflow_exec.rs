//! A workflow's run: each delegate monitor runs in order and records its own
//! alerts, then each chained trigger's expression is read over the delegates
//! that triggered, and the chained alerts it opens, keeps or completes are
//! recorded in the workflow's own alert register. A dry run records nothing
//! and sees no delegate as triggered, as the plugin's does.

use std::collections::BTreeMap;

use oss_ext::doc_sink::Doc;
use oss_format::{MAX_MONITOR_BYTES, MonitorEntry};
use oss_meta::{MetaError, Monitors, new_id};
use oss_rest::{JSON, Request, Response, RestError};
use serde_json::{Value, json};

use super::alert::{self, history_doc};
use super::alert_routes::HISTORY_INDEX;
use super::execute::instant;
use super::notify;
use super::workflow_chain::Narrow;
use super::workflow_expr::evaluate;
use super::{AlertingService, alerting, bad, failed, now_millis, status_cause};
use crate::route_util::{flag, read_body};

/// The alert document's schema version, as the plugin writes it.
const SCHEMA_VERSION: i64 = 6;
/// The longest acknowledge body.
const MAX_REQUEST_BYTES: usize = 1 << 20;

/// One chained trigger's outcome in a run.
struct Chained<'a> {
    id: &'a str,
    name: &'a str,
    severity: &'a str,
    triggered: bool,
    error: Option<String>,
    associated: Vec<String>,
}

fn opened(wid: &str, wname: &str, t: &Chained<'_>, now: i64, execution: &str) -> Value {
    json!({
        "id": alert::alert_id(wid),
        "version": 1,
        "monitor_id": "",
        "workflow_id": wid,
        "workflow_name": wname,
        "associated_alert_ids": t.associated,
        "schema_version": SCHEMA_VERSION,
        "monitor_version": -1,
        "monitor_name": "",
        "execution_id": execution,
        "trigger_id": t.id,
        "trigger_name": t.name,
        "finding_ids": [],
        "related_doc_ids": [],
        "state": "ACTIVE",
        "error_message": null,
        "alert_history": [],
        "severity": t.severity,
        "action_execution_results": [],
        "start_time": now,
        "last_notification_time": now,
        "end_time": null,
        "acknowledged_time": null,
    })
}

/// The chained alerts after a run, or `None` when it changes nothing: an
/// ACTIVE alert (or one a failed action left in ERROR) whose trigger holds
/// again is kept active and its version moves, an
/// acknowledged one is left as it is, a trigger that cleared completes its
/// alert, and a trigger whose expression failed leaves its alert alone.
fn after_run(
    current: &[Value],
    wf: (&str, &str),
    outcomes: &[Chained<'_>],
    now: i64,
    execution: &str,
) -> Option<Vec<Value>> {
    let mut next = Vec::new();
    let mut changed = false;
    for t in outcomes {
        let existing = current.iter().find(|a| a["trigger_id"] == t.id);
        match (existing, t.triggered, t.error.is_some()) {
            (Some(old), _, true) => next.push(old.clone()),
            (None, true, false) => {
                next.push(opened(wf.0, wf.1, t, now, execution));
                changed = true;
            }
            (Some(old), true, false)
                if matches!(old["state"].as_str(), Some("ACTIVE" | "ERROR")) =>
            {
                let mut a = old.clone();
                // An alert a failed action left in ERROR is active again.
                a["state"] = json!("ACTIVE");
                a["error_message"] = Value::Null;
                a["version"] = json!(old["version"].as_i64().unwrap_or(0).saturating_add(1));
                a["last_notification_time"] = json!(now);
                a["associated_alert_ids"] = json!(t.associated);
                next.push(a);
                changed = true;
            }
            (Some(old), true, false) => next.push(old.clone()),
            (Some(_), false, false) => changed = true,
            (None, _, _) => {}
        }
    }
    // An alert of a trigger the workflow no longer has completes.
    if current
        .iter()
        .any(|a| !outcomes.iter().any(|t| a["trigger_id"] == t.id))
    {
        changed = true;
    }
    changed.then_some(next)
}

impl AlertingService {
    /// One run of the workflow `wf` (stored as `wid` of `tenant`) over the
    /// period ending at `end`: the answer the plugin gives.
    pub(super) fn run_workflow(
        &self,
        tenant: &str,
        wid: &str,
        wf: &Value,
        end: i64,
        dryrun: bool,
    ) -> Result<Value, RestError> {
        let started = now_millis();
        let m = Monitors::new(&self.store, &self.base, tenant)
            .map_err(|_| bad(format!("invalid tenant [{tenant}]")))?;
        let index = m.index().map_err(|e| failed(&e))?;
        // ALLOC: one body buffer a run, MAX_MONITOR_BYTES, reused by each delegate.
        let mut buf = vec![0u8; MAX_MONITOR_BYTES];
        let mut runs = Vec::new();
        let mut fired: Vec<String> = Vec::new();
        let mut alert_ids: Vec<(String, Vec<String>)> = Vec::new();
        let order = delegates(wf);
        // A chained run is checked before any delegate runs: a monitor edited
        // since the put must not leave half a run recorded.
        let chains: Vec<(String, String)> = order
            .iter()
            .filter_map(|(id, from)| Some((id.clone(), from.clone()?)))
            .collect();
        self.check_chains(None, &m, &chains)?;
        let sources: std::collections::BTreeSet<&str> =
            chains.iter().map(|(_, from)| from.as_str()).collect();
        let mut seen: BTreeMap<String, Narrow> = BTreeMap::new();
        for (id, from) in order.iter().map(|(i, f)| (i.clone(), f.clone())) {
            let Some(entry) = index.get(&id).filter(|e| !e.is_workflow()) else {
                continue;
            };
            let Some(monitor) = self.delegate_body(&m, entry, &mut buf)? else {
                continue;
            };
            let answer = if monitor["monitor_type"] == "doc_level_monitor" {
                let narrow = from.as_deref().and_then(|f| seen.get(f));
                let (answer, found) =
                    self.run_doc_narrowed((tenant, Some(&id)), &monitor, end, dryrun, narrow)?;
                if sources.contains(id.as_str()) {
                    seen.insert(id.clone(), found);
                }
                answer
            } else if from.is_some() {
                return Err(alerting(
                    501,
                    "chained findings narrow a document-level delegate only",
                    None,
                ));
            } else {
                self.run_monitor(&monitor, end, dryrun)?
            };
            if !dryrun {
                let ids = self.record(tenant, &monitor, &answer, (&id, entry.version))?;
                if answer["trigger_results"]
                    .as_object()
                    .is_some_and(|t| t.values().any(|r| r["triggered"] == true))
                {
                    fired.push(id.clone());
                }
                alert_ids.push((id, ids));
            }
            runs.push(answer);
        }
        let execution = format!(
            "{}_{}_{}",
            if dryrun { "" } else { wid },
            instant(started),
            new_id().unwrap_or_default()
        );
        let (results, outcomes) = chained_results(wf, &fired, &alert_ids);
        if !dryrun {
            let ctx = json!({
                "monitor": {"_id": wid, "name": wf["name"], "enabled": wf["enabled"]},
                "periodStart": instant(started),
                "error": null,
                "alertGeneratingMonitors": fired,
                "monitorIdToAlertIdsMap": alert_ids
                    .iter()
                    .map(|(id, ids)| (id.clone(), json!(ids)))
                    .collect::<serde_json::Map<String, Value>>(),
            });
            self.record_chained(tenant, (wid, wf), &outcomes, (&execution, &ctx, end))?;
        }
        Ok(json!({
            "execution_id": execution,
            "workflow_name": wf["name"],
            "workflow_id": wid,
            "trigger_results": results,
            "monitor_run_results": runs,
            "execution_start_time": instant(started),
            "execution_end_time": instant(now_millis()),
            "error": null,
        }))
    }

    fn delegate_body(
        &self,
        m: &Monitors,
        entry: &MonitorEntry,
        buf: &mut [u8],
    ) -> Result<Option<Value>, RestError> {
        let Some(len) = m.body_of(entry, buf).map_err(|e| failed(&e))? else {
            return Ok(None);
        };
        Ok(serde_json::from_slice(buf.get(..len).unwrap_or_default()).ok())
    }

    /// Records the chained alerts of a run in the workflow's register, then
    /// sends the actions of its chained triggers that are due, once each: a
    /// send is recorded before it is made and a failed one leaves its alert
    /// in ERROR, as a monitor's.
    fn record_chained(
        &self,
        tenant: &str,
        (wid, wf): (&str, &Value),
        outcomes: &[Chained<'_>],
        (execution, ctx, end): (&str, &Value, i64),
    ) -> Result<(), RestError> {
        let now = now_millis();
        let name = wf["name"].as_str().unwrap_or_default();
        let set = self.alert_set_of(tenant, wid)?;
        let mut sends = Vec::new();
        set.change(|current| {
            let alerts = alert::parse(current)
                .map_err(|_| MetaError::InvalidArgument("a stored alert set is unreadable"))?;
            let moved = after_run(&alerts, (wid, name), outcomes, now, execution);
            let mut next = moved.clone().unwrap_or_else(|| alerts.clone());
            let done = alert::completed(&alerts, &next, now, tenant);
            if let (Some(sink), false) = (&self.history, done.is_empty()) {
                let docs: Vec<Doc> = done.iter().map(history_doc).collect();
                let results = sink
                    .index(HISTORY_INDEX, &docs)
                    .map_err(|_| MetaError::InvalidArgument("alert history is not writable"))?;
                if results.iter().any(|r| r.status >= 300) {
                    return Err(MetaError::InvalidArgument("alert history is not writable"));
                }
            }
            let (due, stamped) = if self.sender.is_some() {
                notify::due(
                    &mut next,
                    wf,
                    ctx,
                    (
                        end,
                        &notify::Run {
                            completed: &done,
                            execution,
                        },
                    ),
                )
            } else {
                (Vec::new(), false)
            };
            sends = due;
            Ok((moved.is_some() || stamped).then(|| alert::write(current, next)))
        })
        .map(|_| ())
        .map_err(|e| failed(&e))?;
        self.deliver(&set, sends, now)
    }

    /// `POST /workflows/{id}/_execute`.
    pub(crate) fn execute_workflow(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let _ = read_body(req, MAX_REQUEST_BYTES, "an execute is over its size bound")?;
        let dryrun = flag(req, "dryrun", false);
        let (m, id) = (self.monitors(req)?, Self::id_of(req)?);
        req.body().reserve(MAX_MONITOR_BYTES)?;
        // ALLOC: one body buffer a request, MAX_MONITOR_BYTES, reserved above.
        let mut buf = vec![0u8; MAX_MONITOR_BYTES];
        let Some((_, workflow)) = self.load_workflow(&m, &id, &mut buf)? else {
            let reason = format!("Can't find workflow with id: {id}");
            return Err(alerting(404, reason.clone(), status_cause(&reason)));
        };
        let tenant = req
            .header("securitytenant")
            .unwrap_or(super::DEFAULT_TENANT);
        let answer = self.run_workflow(tenant, &id, &workflow, now_millis(), dryrun)?;
        resp.send(200, JSON, answer.to_string().as_bytes())
    }

    /// One scheduled run of a stored workflow, recording its alerts.
    ///
    /// # Errors
    ///
    /// A delegate's search or an alert register's refusal.
    pub fn run_scheduled_workflow(
        &self,
        tenant: &str,
        id: &str,
        workflow: &Value,
        period_end_ms: i64,
    ) -> Result<(), RestError> {
        self.run_workflow(tenant, id, workflow, period_end_ms, false)
            .map(|_| ())
    }

    /// `POST /workflows/{id}/_acknowledge/alerts`.
    pub(crate) fn acknowledge_chained(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let raw = read_body(
            req,
            MAX_REQUEST_BYTES,
            "an acknowledge is over its size bound",
        )?;
        let body: Value =
            serde_json::from_slice(&raw).map_err(|e| bad(format!("invalid body: {e}")))?;
        let ids: Vec<String> = body["alerts"]
            .as_array()
            .ok_or_else(|| bad("an acknowledge lists its [alerts]"))?
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
        let id = Self::id_of(req)?;
        let now = now_millis();
        let mut result = None;
        self.alert_set(req, &id)?
            .change(|current| {
                let alerts = alert::parse(current)
                    .map_err(|_| MetaError::InvalidArgument("a stored alert set is unreadable"))?;
                let done = alert::acknowledge(&alerts, &ids, now);
                let write = done
                    .changed
                    .then(|| alert::write(current, done.alerts.clone()));
                result = Some(done);
                Ok(write)
            })
            .map_err(|e| failed(&e))?;
        let done = result.ok_or_else(|| alerting(500, "an acknowledge ran nothing", None))?;
        let failed_list: Vec<Value> = done
            .failed
            .iter()
            .map(|(id, why)| json!({ id: {"failed_reason": why} }))
            .collect();
        let answer = json!({"success": done.success, "failed": failed_list});
        resp.send(200, JSON, answer.to_string().as_bytes())
    }
}

/// The delegate ids of a stored workflow, in their order.
fn delegates(wf: &Value) -> Vec<(String, Option<String>)> {
    let mut list: Vec<(i64, String, Option<String>)> = wf["inputs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| i.pointer("/composite_input/sequence/delegates"))
        .filter_map(Value::as_array)
        .flatten()
        .filter_map(|d| {
            Some((
                d["order"].as_i64().unwrap_or(0),
                d["monitor_id"].as_str()?.to_owned(),
                d["chained_monitor_findings"]["monitor_id"]
                    .as_str()
                    .map(str::to_owned),
            ))
        })
        .collect();
    list.sort();
    list.into_iter().map(|(_, id, from)| (id, from)).collect()
}

/// Each chained trigger of `wf` over the delegates that `fired`: the
/// plugin's `trigger_results` and the outcomes to record.
fn chained_results<'a>(
    wf: &'a Value,
    fired: &[String],
    alert_ids: &[(String, Vec<String>)],
) -> (Value, Vec<Chained<'a>>) {
    let mut results = serde_json::Map::new();
    let mut outcomes = Vec::new();
    for trigger in wf["triggers"].as_array().into_iter().flatten() {
        let Some(body) = trigger.get("chained_alert_trigger") else {
            continue;
        };
        let source = body["condition"]["script"]["source"]
            .as_str()
            .unwrap_or_default();
        let (triggered, error, named) = match evaluate(source, fired) {
            Ok(e) => (e.triggered, None, e.named),
            Err(text) => (false, Some(text), Vec::new()),
        };
        let associated: Vec<String> = alert_ids
            .iter()
            .filter(|(m, _)| fired.contains(m) && named.contains(m))
            .flat_map(|(_, ids)| ids.iter().cloned())
            .collect();
        let id = body["id"].as_str().unwrap_or_default();
        results.insert(
            id.to_owned(),
            json!({
                "name": body["name"],
                "triggered": triggered,
                "action_results": {},
                "error": error,
            }),
        );
        outcomes.push(Chained {
            id,
            name: body["name"].as_str().unwrap_or_default(),
            severity: body["severity"].as_str().unwrap_or("1"),
            triggered,
            error,
            associated,
        });
    }
    (Value::Object(results), outcomes)
}
