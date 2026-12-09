//! One run of a document-level monitor: the documents added since its
//! checkpoint, each stored query matched to them by search, a finding for
//! each matching document, and the checkpoint advanced in the alert register.
//!
//! `_seq_no` is per shard, so the checkpoint is per index and shard
//! (`index/shard`). A shard seen for the first time is only marked at its
//! newest `_seq_no`: a monitor reports what is written after it starts.

use std::collections::BTreeMap;

use oss_ext::doc_sink::Doc;
use oss_rest::RestError;
use serde_json::{Map, Value, json};

use super::alert;
use super::doc_trigger;
use super::execute::{instant, period_millis};
use super::workflow_chain::Narrow;
use super::{AlertingService, alerting, failed, now_millis};

/// The index findings are written to.
pub(super) const FINDINGS_INDEX: &str = ".opensearch-alerting-finding-history-write";
/// The most hits a page of a query reads.
const PAGE: usize = 1000;
/// The most documents one run reports.
const MAX_DOCS: usize = 10_000;
const MATCH_ALL: &str = "{\"match_all\":{}}";
/// The checkpoint of a shard with no document yet: below the first `_seq_no`.
const EMPTY_MARK: i64 = -1;

/// A document that matched, with the stored queries (by position) it matched.
pub(super) struct Found {
    pub(super) index: String,
    pub(super) id: String,
    pub(super) queries: Vec<usize>,
}

/// Whether a chained delegate keeps document `id` of `index`: in an index
/// its source matched in, only the documents the source matched.
fn allowed(only: Option<&Narrow>, index: &str, id: &str) -> bool {
    only.and_then(|n| n.get(index))
        .is_none_or(|ids| ids.contains(id))
}

impl AlertingService {
    /// The shards a monitor walks: the live units of a shard mode, never a
    /// retired one whose documents are still published.
    fn live_shards(&self, index: &str) -> Result<Vec<u32>, RestError> {
        let Some(descriptors) = &self.descriptors else {
            return Ok(vec![0]);
        };
        // ALLOC: one descriptor buffer a monitored index, once a run.
        let mut buf = vec![0u8; self.buffer_bytes];
        match descriptors.get(index, &mut buf) {
            Ok(Some(record)) => Ok(oss_cluster::routing::IndexRouting::live_of(
                record.number_of_shards.max(1),
                record.unit_layout,
            )),
            Ok(None) => Err(alerting(404, format!("index [{index}] not found"), None)),
            Err(e) => Err(failed(&e)),
        }
    }

    /// The documents above `checkpoint` that match `queries`, and the
    /// checkpoint to keep.
    fn walk(
        &self,
        indices: &[String],
        queries: &[Value],
        (checkpoint, dryrun): (&BTreeMap<String, i64>, bool),
        only: Option<&Narrow>,
    ) -> Result<(Vec<Found>, BTreeMap<String, i64>), RestError> {
        let Some(matches) = &self.matches else {
            return Err(alerting(
                503,
                "this node has no search to run a document-level monitor",
                None,
            ));
        };
        let mut keep = checkpoint.clone();
        let mut found: BTreeMap<(String, String), Vec<usize>> = BTreeMap::new();
        for index in indices {
            for shard in self.live_shards(index)? {
                let key = format!("{index}/{shard}");
                let newest = matches.newest(index, shard, MATCH_ALL)?;
                // A shard seen for the first time is marked at its newest
                // document, or before the first one when it has none; a dry
                // run reads it from the start and marks nothing.
                let from = match (checkpoint.get(&key).copied(), dryrun) {
                    (Some(from), _) => from,
                    (None, true) => EMPTY_MARK,
                    (None, false) => {
                        keep.insert(key, newest.unwrap_or(EMPTY_MARK));
                        continue;
                    }
                };
                let Some(newest) = newest else { continue };
                if newest <= from {
                    continue;
                }
                for (at, q) in queries.iter().enumerate() {
                    let dsl = json!({"query_string": {"query": q["query"]}}).to_string();
                    let mut after = Some(from);
                    loop {
                        let page = matches.page(index, shard, &dsl, newest, after, PAGE)?;
                        let Some(last) = page.last().map(|h| h.seq_no) else {
                            break;
                        };
                        for hit in page.iter().filter(|h| allowed(only, index, &h.id)) {
                            let at_doc = found.entry((index.clone(), hit.id.clone())).or_default();
                            if !at_doc.contains(&at) {
                                at_doc.push(at);
                            }
                        }
                        if page.len() < PAGE || found.len() >= MAX_DOCS {
                            break;
                        }
                        after = Some(last);
                    }
                }
                keep.insert(key, newest);
            }
        }
        let docs = found
            .into_iter()
            .take(MAX_DOCS)
            .map(|((index, id), queries)| Found { index, id, queries })
            .collect();
        Ok((docs, keep))
    }

    /// One run of a document-level `monitor` of `tenant` (stored as `id`
    /// when it has an id) over the period ending at `end`. Unless `dryrun`,
    /// findings are written and the checkpoint advanced.
    pub(super) fn run_doc_monitor(
        &self,
        who: (&str, Option<&str>),
        monitor: &Value,
        end: i64,
        dryrun: bool,
    ) -> Result<Value, RestError> {
        Ok(self.run_doc_narrowed(who, monitor, end, dryrun, None)?.0)
    }

    /// As [`Self::run_doc_monitor`], keeping only the documents `only` allows
    /// in the indices it names, and answering with the documents that matched.
    pub(super) fn run_doc_narrowed(
        &self,
        (tenant, id): (&str, Option<&str>),
        monitor: &Value,
        end: i64,
        dryrun: bool,
        only: Option<&Narrow>,
    ) -> Result<(Value, Narrow), RestError> {
        let start = end.saturating_sub(period_millis(monitor, end));
        let input = &monitor["inputs"][0]["doc_level_input"];
        let indices: Vec<String> = input["indices"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
        let queries: Vec<Value> = input["queries"].as_array().cloned().unwrap_or_default();
        let set = match id {
            Some(id) => Some(self.alert_set_of(tenant, id)?),
            None => None,
        };
        let stored = match &set {
            Some(s) => s.read().map_err(|e| failed(&e))?,
            None => Vec::new(),
        };
        let (docs, keep) = self.walk(
            &indices,
            &queries,
            (&alert::checkpoint(&stored), dryrun),
            only,
        )?;
        if let (false, Some(set), Some(id)) = (dryrun, &set, id) {
            self.write_findings(monitor, id, &queries, &docs)?;
            set.change(|current| {
                let alerts = alert::parse(current).map_err(|_| {
                    oss_meta::MetaError::InvalidArgument("a stored alert set is unreadable")
                })?;
                Ok((alert::checkpoint(current) != keep)
                    .then(|| alert::write_with(current, alerts, &keep)))
            })
            .map_err(|e| failed(&e))?;
        }
        // The documents each query matched, by the query's id; a query that
        // matched nothing is left out.
        let mut results = Map::new();
        for (at, q) in queries.iter().enumerate() {
            let matched: Vec<String> = docs
                .iter()
                .filter(|d| d.queries.contains(&at))
                .map(|d| format!("{}|{}", d.id, d.index))
                .collect();
            if !matched.is_empty() {
                results.insert(
                    q["id"].as_str().unwrap_or_default().to_owned(),
                    json!(matched),
                );
            }
        }
        let mut answers = Map::new();
        for trigger in monitor["triggers"].as_array().into_iter().flatten() {
            let Some(body) = trigger.get("document_level_trigger") else {
                continue;
            };
            let source = body["condition"]["script"]["source"]
                .as_str()
                .unwrap_or_default();
            let (hits, error) = match doc_trigger::evaluate(source, &queries, &docs) {
                Ok(picked) => (
                    picked
                        .into_iter()
                        .filter_map(|d| docs.get(d))
                        .map(|d| format!("{}|{}", d.id, d.index))
                        .collect::<Vec<_>>(),
                    Value::Null,
                ),
                Err(text) => (Vec::new(), json!(text)),
            };
            answers.insert(
                body["id"].as_str().unwrap_or_default().to_owned(),
                json!({
                    "name": body["name"],
                    "triggeredDocs": hits,
                    "action_results": {},
                    "error": error,
                }),
            );
        }
        // ALLOC: the documents of one run, at most MAX_DOCS ids, kept by a workflow only for a source.
        let mut matched = Narrow::new();
        for d in &docs {
            matched
                .entry(d.index.clone())
                .or_default()
                .insert(d.id.clone());
        }
        let answer = json!({
            "monitor_name": monitor["name"],
            "period_start": instant(start),
            "period_end": instant(end),
            "error": null,
            "input_results": {
                "results": [Value::Object(results)],
                "ppl_query_results": [],
                "ppl_num_results": null,
                "error": null,
            },
            "trigger_results": answers,
        });
        Ok((answer, matched))
    }

    /// A finding for each document in `docs`, keyed by monitor and document so
    /// a run repeated after a crash writes the same ones.
    fn write_findings(
        &self,
        monitor: &Value,
        id: &str,
        queries: &[Value],
        docs: &[Found],
    ) -> Result<(), RestError> {
        let Some(sink) = &self.history else {
            return Ok(());
        };
        if docs.is_empty() {
            return Ok(());
        }
        let now = now_millis();
        let findings: Vec<Doc> = docs
            .iter()
            .map(|d| {
                let matched: Vec<&Value> =
                    d.queries.iter().filter_map(|at| queries.get(*at)).collect();
                Doc {
                    id: Some(format!("{id}_{}_{}", d.index, d.id)),
                    source: json!({
                        "related_doc_ids": [d.id],
                        "monitor_id": id,
                        "monitor_name": monitor["name"],
                        "index": d.index,
                        "queries": matched,
                        "timestamp": now,
                        "document_list": [{"index": d.index, "id": d.id, "found": true, "document": {}}],
                    })
                    .to_string()
                    .into_bytes(),
                }
            })
            .collect();
        let results = sink
            .index(FINDINGS_INDEX, &findings)
            .map_err(|_| alerting(500, "findings are not writable", None))?;
        if results.iter().any(|r| r.status >= 300) {
            return Err(alerting(500, "findings are not writable", None));
        }
        Ok(())
    }
}
