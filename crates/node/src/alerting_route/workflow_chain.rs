//! Chained findings: a delegate of a workflow may name an earlier
//! document-level delegate whose matches of the same run narrow its own, per
//! index. An index the earlier delegate matched nothing in is not narrowed.

use std::collections::{BTreeMap, BTreeSet};

use oss_format::MAX_MONITOR_BYTES;
use oss_meta::Monitors;
use oss_rest::{Request, RestError};
use serde_json::{Map, Value, json};

use super::{AlertingService, alerting, bad, failed, refuse};

/// The documents an earlier delegate matched in a run: ids by index.
pub(super) type Narrow = BTreeMap<String, BTreeSet<String>>;

const DOC_LEVEL: &str = "doc_level_monitor";

/// The delegate a delegate chains its findings from: its
/// `chained_monitor_findings.monitor_id`, `None` when it has none.
pub(super) fn source_of(delegate: &Value) -> Result<Option<String>, RestError> {
    let Some(chain) = delegate.get("chained_monitor_findings") else {
        return Ok(None);
    };
    if chain.is_null() {
        return Ok(None);
    }
    if !matches!(&chain["monitor_ids"], Value::Null)
        && chain["monitor_ids"]
            .as_array()
            .is_none_or(|ids| !ids.is_empty())
    {
        return Err(refuse(
            501,
            "alerting_exception",
            "chained findings of several monitors are not served by this node: name one [monitor_id]",
        ));
    }
    chain["monitor_id"]
        .as_str()
        .map(|id| Some(id.to_owned()))
        .ok_or_else(|| bad("a delegate's [chained_monitor_findings] needs its [monitor_id]"))
}

/// The plugin's checks of each chain, over `(order, monitor id, source)` of
/// every delegate: the source is a delegate that runs earlier.
pub(super) fn reasons(entries: &[(i64, &str, Option<&str>)]) -> Vec<String> {
    let mut out = Vec::new();
    for (order, id, source) in entries {
        let Some(source) = source else { continue };
        match entries.iter().find(|(_, other, _)| other == source) {
            None => out.push(format!(
                "Chained Findings Monitor {source} doesn't exist in sequence"
            )),
            Some((at, _, _)) if at >= order => out.push(format!(
                "Chained Findings Monitor {source} should be executed before monitor {id}"
            )),
            Some(_) => {}
        }
    }
    out
}

/// Fills in what the plugin stores beside a chained delegate's source: an
/// empty `monitor_ids`.
pub(super) fn normalize(stored: &mut Map<String, Value>) {
    let Some(inputs) = stored.get_mut("inputs").and_then(Value::as_array_mut) else {
        return;
    };
    for input in inputs {
        let Some(delegates) = input
            .pointer_mut("/composite_input/sequence/delegates")
            .and_then(Value::as_array_mut)
        else {
            continue;
        };
        for chain in delegates
            .iter_mut()
            .filter_map(|d| d.get_mut("chained_monitor_findings"))
            .filter_map(Value::as_object_mut)
        {
            chain.entry("monitor_ids").or_insert_with(|| json!([]));
        }
    }
}

impl AlertingService {
    /// The types of the monitors `ids` name, one body read each: `None` for
    /// an id that is not a monitor of the tenant.
    fn kinds(
        m: &Monitors,
        ids: &BTreeSet<&str>,
    ) -> Result<BTreeMap<String, Option<String>>, RestError> {
        let index = m.index().map_err(|e| failed(&e))?;
        // ALLOC: one body buffer, MAX_MONITOR_BYTES, reused by each read.
        let mut buf = vec![0u8; MAX_MONITOR_BYTES];
        let mut out = BTreeMap::new();
        for id in ids {
            let Some(entry) = index.get(id).filter(|e| !e.is_workflow()) else {
                out.insert((*id).to_owned(), None);
                continue;
            };
            let len = m
                .body_of(entry, &mut buf)
                .map_err(|e| failed(&e))?
                .ok_or_else(|| not_served("a monitor whose body is unreadable"))?;
            let body: Value = serde_json::from_slice(buf.get(..len).unwrap_or_default())
                .map_err(|_| not_served("a monitor whose body is unreadable"))?;
            out.insert(
                (*id).to_owned(),
                body["monitor_type"].as_str().map(str::to_owned),
            );
        }
        Ok(out)
    }

    /// Checks the monitors a put or a run chains: the source is a
    /// document-level monitor (a query-level one is the plugin's 400) and so
    /// is the delegate that reads it (anything else is not served here).
    /// Reads each monitor named once, only when there is a chain.
    pub(super) fn check_chains(
        &self,
        req: Option<&mut Request<'_>>,
        m: &Monitors,
        chains: &[(String, String)],
    ) -> Result<(), RestError> {
        if chains.is_empty() {
            return Ok(());
        }
        if let Some(req) = req {
            req.body().reserve(MAX_MONITOR_BYTES)?;
        }
        let ids: BTreeSet<&str> = chains
            .iter()
            .flat_map(|(t, s)| [t.as_str(), s.as_str()])
            .collect();
        let kinds = Self::kinds(m, &ids)?;
        let kind = |id: &str| kinds.get(id).and_then(Option::as_deref);
        for (target, source) in chains {
            match kind(source) {
                None | Some(DOC_LEVEL) => {}
                Some("query_level_monitor") => {
                    let reason = "Query level monitor can't be part of chained findings";
                    return Err(alerting(
                        400,
                        reason,
                        Some(format!("java.lang.IllegalArgumentException: {reason}")),
                    ));
                }
                Some(other) => return Err(not_served(&format!("a {other} as the source"))),
            }
            if kind(target).is_some_and(|k| k != DOC_LEVEL) {
                return Err(not_served(
                    "a delegate that is not a document-level monitor",
                ));
            }
        }
        Ok(())
    }
}

fn not_served(what: &str) -> RestError {
    refuse(
        501,
        "alerting_exception",
        format!("chained findings with {what} are not served by this node"),
    )
}
