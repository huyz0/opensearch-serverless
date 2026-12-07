//! `/_plugins/_alerting/workflows`: a workflow is a composite monitor, an
//! ordered list of delegate monitors with chained alert triggers over what
//! they did. It is an entry of the tenant's monitor index like a monitor, its
//! delegates carried in the entry so that deleting a monitor a workflow names
//! is refused from the one index read the delete already makes.

use oss_format::{MAX_DELEGATES, MAX_MONITOR_BYTES, MonitorEntry};
use oss_meta::{MonitorDeleted, Monitors, PutGuard, PutOutcome, PutRefusal, new_id};
use oss_rest::{Exception, JSON, Request, Response, RestError};
use serde_json::{Map, Value, json};

use super::monitor::{schedule_of, set_id};
use super::workflow_chain::{self as chain, source_of};
use super::{AlertingService, alerting, bad, failed, now_millis, refuse, status_cause};
use crate::route_util::read_body;

/// The longest workflow name.
const MAX_NAME_CHARS: usize = 256;
/// The most chained triggers a workflow has.
const MAX_TRIGGERS: usize = 100;
/// The workflows named in a monitor's `associated_workflows` that are read
/// for their names; the rest are named by id alone.
const MAX_ASSOCIATED_NAMES: usize = 10;
/// The plugin's name for the only kind of workflow.
const KIND: &str = "composite";

/// A put's body, checked.
pub(super) struct Checked {
    pub(super) stored: Value,
    pub(super) enabled: bool,
    pub(super) schedule: String,
    pub(super) delegates: Vec<String>,
    pub(super) chains: Chains,
}

/// Delegates that chain their findings, each with the delegate it chains from.
pub(super) type Chains = Vec<(String, String)>;

fn validation(reasons: &[impl AsRef<str>]) -> RestError {
    let mut text = String::from("Validation Failed: ");
    for (n, reason) in reasons.iter().enumerate() {
        text.push_str(&format!("{}: {};", n.saturating_add(1), reason.as_ref()));
    }
    refuse(400, "action_request_validation_exception", text)
}

/// The delegate ids of `inputs` in their `order` and the chains among them,
/// with the plugin's checks.
fn delegates_of(inputs: &[Value]) -> Result<(Vec<String>, Chains), RestError> {
    if inputs.is_empty() {
        return Err(validation(&["Input list can not be empty."]));
    }
    let list = inputs
        .iter()
        .find_map(|i| i.pointer("/composite_input/sequence/delegates"))
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    if list.is_empty() {
        return Err(validation(&["Delegates list can not be empty."]));
    }
    if list.len() > MAX_DELEGATES {
        return Err(bad(format!(
            "a workflow names at most {MAX_DELEGATES} delegate monitors"
        )));
    }
    let mut ordered: Vec<(i64, String)> = Vec::with_capacity(list.len());
    let mut sources: Vec<Option<String>> = Vec::with_capacity(list.len());
    for delegate in list {
        let id = delegate["monitor_id"]
            .as_str()
            .ok_or_else(|| bad("a delegate needs its [monitor_id]"))?;
        ordered.push((delegate["order"].as_i64().unwrap_or(0), id.to_owned()));
        sources.push(source_of(delegate)?);
    }
    let mut reasons: Vec<String> = Vec::new();
    let orders: std::collections::BTreeSet<i64> = ordered.iter().map(|(o, _)| *o).collect();
    if orders.len() != ordered.len() {
        reasons.push(
            "Sequence ordering of delegate monitor shouldn't contain duplicate order values".into(),
        );
    }
    let names: std::collections::BTreeSet<&str> = ordered.iter().map(|(_, m)| m.as_str()).collect();
    if names.len() != ordered.len() {
        reasons.push("Duplicate delegates not allowed".into());
    }
    let entries: Vec<(i64, &str, Option<&str>)> = ordered
        .iter()
        .zip(&sources)
        .map(|((o, m), s)| (*o, m.as_str(), s.as_deref()))
        .collect();
    reasons.extend(chain::reasons(&entries));
    if !reasons.is_empty() {
        return Err(validation(&reasons));
    }
    let chains = ordered
        .iter()
        .zip(sources)
        .filter_map(|((_, m), s)| Some((m.clone(), s?)))
        .collect();
    ordered.sort();
    Ok((ordered.into_iter().map(|(_, m)| m).collect(), chains))
}

impl Checked {
    /// Checks a put's body and fills in what the plugin fills in.
    pub(super) fn from_put(
        body: &Value,
        now_ms: i64,
        min_interval_secs: u64,
        replacing: bool,
    ) -> Result<Self, RestError> {
        let fields = body
            .as_object()
            .ok_or_else(|| bad("the body must be an object"))?;
        let name = fields
            .get("name")
            .and_then(Value::as_str)
            .filter(|n| !n.trim().is_empty())
            .ok_or_else(|| bad("Workflow name is null"))?;
        if name.chars().count() > MAX_NAME_CHARS {
            return Err(bad(format!(
                "a workflow name is at most {MAX_NAME_CHARS} characters"
            )));
        }
        if fields
            .get("workflow_type")
            .and_then(Value::as_str)
            .is_some_and(|t| t != KIND)
        {
            return Err(refuse(
                500,
                "illegal_state_exception",
                format!("Workflow type should be one of [{KIND}]"),
            ));
        }
        let enabled = fields.get("enabled").map_or(Ok(true), |v| {
            v.as_bool()
                .ok_or_else(|| bad("[enabled] must be true or false"))
        })?;
        let schedule = schedule_of(body, min_interval_secs)
            .map_err(|r| refuse(400, "illegal_argument_exception", r.reason))?;
        let inputs = fields
            .get("inputs")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        let (delegates, chains) = delegates_of(inputs)?;
        // ALLOC: the body as a map, at most the body bound, once a put.
        let mut stored = fields.clone();
        normalize_triggers(&mut stored)?;
        stored.insert("type".to_owned(), json!("workflow"));
        stored.insert("workflow_type".to_owned(), json!(KIND));
        stored.insert("enabled".to_owned(), json!(enabled));
        stored.insert("last_update_time".to_owned(), json!(now_ms));
        stored.insert(
            "enabled_time".to_owned(),
            if enabled { json!(now_ms) } else { Value::Null },
        );
        stored.insert(
            "schema_version".to_owned(),
            json!(if replacing { 9 } else { 0 }),
        );
        chain::normalize(&mut stored);
        stored.entry("triggers").or_insert_with(|| json!([]));
        stored.insert("owner".to_owned(), json!("alerting"));
        stored
            .entry("audit_delegate_monitor_alerts")
            .or_insert_with(|| json!(true));
        Ok(Self {
            stored: Value::Object(stored),
            enabled,
            schedule,
            delegates,
            chains,
        })
    }
}

/// Fills in the ids of the chained triggers.
fn normalize_triggers(body: &mut Map<String, Value>) -> Result<(), RestError> {
    let Some(triggers) = body.get_mut("triggers") else {
        return Ok(());
    };
    let triggers = triggers
        .as_array_mut()
        .ok_or_else(|| bad("[triggers] must be an array"))?;
    if triggers.len() > MAX_TRIGGERS {
        return Err(bad(format!(
            "a workflow holds at most {MAX_TRIGGERS} triggers"
        )));
    }
    for trigger in triggers {
        let kinds = trigger
            .as_object_mut()
            .ok_or_else(|| bad("a trigger must be an object"))?;
        for inner in kinds.values_mut().filter_map(Value::as_object_mut) {
            set_id(inner).map_err(|r| refuse(r.status, "alerting_exception", r.reason))?;
        }
    }
    Ok(())
}

fn not_found(reason: &str) -> RestError {
    alerting(404, reason, status_cause(reason))
}

impl AlertingService {
    fn checked_workflow(
        &self,
        req: &mut Request<'_>,
        replacing: bool,
    ) -> Result<Checked, RestError> {
        let bytes = read_body(req, MAX_MONITOR_BYTES, "a workflow is over its size bound")?;
        let body: Value =
            serde_json::from_slice(&bytes).map_err(|e| bad(format!("invalid body: {e}")))?;
        Checked::from_put(&body, now_millis(), self.min_interval_secs, replacing)
    }

    /// The `{id, name}` of each workflow that names a monitor, the first few
    /// by their bodies' names and the rest by id.
    pub(super) fn workflow_names(
        &self,
        m: &Monitors,
        workflows: &[(String, MonitorEntry)],
        buf: &mut [u8],
    ) -> Result<Vec<Value>, RestError> {
        let mut out = Vec::with_capacity(workflows.len());
        for (n, (id, entry)) in workflows.iter().enumerate() {
            let mut item = json!({"id": id});
            if n < MAX_ASSOCIATED_NAMES
                && let Some(len) = m.body_of(entry, buf).map_err(|e| failed(&e))?
                && let Ok(body) =
                    serde_json::from_slice::<Value>(buf.get(..len).unwrap_or_default())
            {
                item["name"] = body["name"].clone();
            }
            out.push(item);
        }
        Ok(out)
    }

    /// The refusal of a put naming delegates that are not monitors: the
    /// plugin's 403 naming the ones it could not read.
    fn bad_delegates(m: &Monitors, delegates: &[String]) -> RestError {
        let missing: Vec<&str> = match m.index() {
            Ok(index) => delegates
                .iter()
                .filter(|d| index.get(d).is_none_or(MonitorEntry::is_workflow))
                .map(String::as_str)
                .collect(),
            Err(_) => delegates.iter().map(String::as_str).collect(),
        };
        let reason = format!(
            "User doesn't have read permissions for one or more configured monitors {}",
            missing.join(", ")
        );
        alerting(403, reason.clone(), status_cause(&reason))
    }

    fn store_workflow(
        m: &Monitors,
        id: &str,
        checked: &Checked,
        guard: PutGuard,
        wanted: (i64, i64),
    ) -> Result<(i64, i64), RestError> {
        // ALLOC: the workflow's text, at most MAX_MONITOR_BYTES, checked by the put.
        let bytes = checked.stored.to_string().into_bytes();
        let outcome = m
            .put_entry(
                id,
                &bytes,
                (checked.enabled, &checked.schedule, &checked.delegates),
                now_millis(),
                guard,
            )
            .map_err(|e| failed(&e))?;
        match outcome {
            PutOutcome::Stored(p) => Ok((p.version, p.seq_no)),
            PutOutcome::Refused(PutRefusal::NotFound) => {
                Err(not_found(&format!("Workflow with {id} is not found")))
            }
            PutOutcome::Refused(PutRefusal::Conflict) => {
                let current = m
                    .index()
                    .ok()
                    .and_then(|i| i.get(id).map(|e| e.seq_no))
                    .unwrap_or_default();
                let (seq, term) = wanted;
                let reason = format!(
                    "[{id}]: version conflict, required seqNo [{seq}], primary term [{term}]. \
                     current document has seqNo [{current}] and primary term [1]"
                );
                Err(alerting(
                    409,
                    reason.clone(),
                    Some(format!(
                        "org.opensearch.index.engine.VersionConflictEngineException: {reason}"
                    )),
                ))
            }
            PutOutcome::Refused(PutRefusal::BadDelegate) => {
                Err(Self::bad_delegates(m, &checked.delegates))
            }
            PutOutcome::Refused(PutRefusal::AlreadyExists) => Err(refuse(
                409,
                "alerting_exception",
                "the workflow id is taken",
            )),
        }
    }
}

fn answer(
    resp: &mut Response<'_>,
    status: u16,
    id: &str,
    put: (i64, i64),
    workflow: &Value,
) -> Result<(), RestError> {
    let body = json!({
        "_id": id,
        "_version": put.0,
        "_seq_no": put.1,
        "_primary_term": 1,
        "workflow": workflow,
    });
    resp.send(status, JSON, body.to_string().as_bytes())
}

impl AlertingService {
    /// `POST /workflows`: a new workflow under a fresh id.
    pub(crate) fn create_workflow(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let m = self.monitors(req)?;
        let checked = self.checked_workflow(req, false)?;
        self.check_chains(Some(req), &m, &checked.chains)?;
        let id = new_id().map_err(|e| refuse(500, "alerting_exception", e.to_string()))?;
        let put = Self::store_workflow(&m, &id, &checked, PutGuard::Absent, (0, 0))?;
        answer(resp, 201, &id, put, &checked.stored)
    }

    /// `PUT /workflows/{id}`: replaces a workflow that exists, when its
    /// `if_seq_no` and `if_primary_term` are the ones asked for.
    pub(crate) fn update_workflow(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let (m, id) = (self.monitors(req)?, Self::id_of(req)?);
        let number = |name: &str| -> Result<Option<i64>, RestError> {
            req.param(name).map_or(Ok(None), |v| {
                v.parse::<i64>()
                    .map(Some)
                    .map_err(|_| bad(format!("[{name}] must be a number")))
            })
        };
        let (seq, term) = (number("if_seq_no")?, number("if_primary_term")?);
        let if_seq_no = match (seq, term) {
            (Some(s), Some(1) | None) => Some(s),
            (Some(_), Some(_)) => Some(i64::MIN),
            (None, _) => None,
        };
        let checked = self.checked_workflow(req, true)?;
        self.check_chains(Some(req), &m, &checked.chains)?;
        let wanted = (seq.unwrap_or_default(), term.unwrap_or(1));
        let put = Self::store_workflow(&m, &id, &checked, PutGuard::Exists { if_seq_no }, wanted)?;
        answer(resp, 200, &id, put, &checked.stored)
    }

    /// The stored workflow and its entry, or `None` for an id the tenant lacks.
    pub(super) fn load_workflow(
        &self,
        m: &Monitors,
        id: &str,
        buf: &mut [u8],
    ) -> Result<Option<(MonitorEntry, Value)>, RestError> {
        let Some((entry, n)) = m.get(id, buf).map_err(|e| failed(&e))? else {
            return Ok(None);
        };
        if !entry.is_workflow() {
            return Ok(None);
        }
        let workflow: Value = serde_json::from_slice(buf.get(..n).unwrap_or_default())
            .map_err(|_| refuse(500, "alerting_exception", "a stored workflow is unreadable"))?;
        Ok(Some((entry, workflow)))
    }

    /// `GET /workflows/{id}`.
    pub(crate) fn get_workflow(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let (m, id) = (self.monitors(req)?, Self::id_of(req)?);
        req.body().reserve(MAX_MONITOR_BYTES)?;
        // ALLOC: one body buffer a request, MAX_MONITOR_BYTES, reserved above.
        let mut buf = vec![0u8; MAX_MONITOR_BYTES];
        let Some((entry, workflow)) = self.load_workflow(&m, &id, &mut buf)? else {
            return Err(not_found("Workflow not found."));
        };
        answer(resp, 200, &id, (entry.version, entry.seq_no), &workflow)
    }

    /// `DELETE /workflows/{id}`, with its delegates under `deleteDelegateMonitors`.
    pub(crate) fn delete_workflow(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let (m, id) = (self.monitors(req)?, Self::id_of(req)?);
        let with = crate::route_util::flag(req, "deleteDelegateMonitors", false);
        let old = match m.delete_kind(&id, true, with).map_err(|e| failed(&e))? {
            MonitorDeleted::Removed(old, _) => old,
            MonitorDeleted::Missing => return Err(not_found("Workflow not found.")),
            MonitorDeleted::InUse(shared) => {
                return Err(RestError::exception(
                    403,
                    Exception::new(
                        "alerting_exception",
                        format!("Not allowed to delete {} monitors", shared.join(", ")),
                    )
                    .with_own_root()
                    .caused_by(Exception::new("illegal_state_exception", "").with_null_reason()),
                ));
            }
        };
        let body = json!({
            "_id": id,
            "_version": old.version.saturating_add(1),
            "NON_DELETED_MONITORS": null,
        });
        resp.send(200, JSON, body.to_string().as_bytes())
    }
}
