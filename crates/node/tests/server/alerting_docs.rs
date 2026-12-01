//! docs/specs/alerting AC-6: a document-level monitor reports what is
//! written after it starts, once, as findings.

use crate::alerting_routes::{BASE, call, monitor, rig};

use std::sync::{Arc, Mutex};

use oss_blob::BlobStore;
use oss_coordinator::docs::by_query::Hit;
use oss_ext::doc_sink::{Doc, DocResult, DocSink};
use oss_ext::host::HostError;
use oss_node::alerting_route::AlertingService;
use oss_node::shard_matches::ShardMatches;
use oss_rest::RestError;
use serde_json::{Value, json};

/// Documents of one index: id, shard, sequence number and city.
#[derive(Default)]
struct Docs(Mutex<Vec<(String, u32, i64, String)>>);

impl Docs {
    fn add(&self, id: &str, shard: u32, seq: i64, city: &str) {
        self.0
            .lock()
            .unwrap()
            .push((id.to_owned(), shard, seq, city.to_owned()));
    }
}

impl ShardMatches for Docs {
    fn newest(&self, _: &str, shard: u32, _: &str) -> Result<Option<i64>, RestError> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|d| d.1 == shard)
            .map(|d| d.2)
            .max())
    }

    fn page(
        &self,
        _: &str,
        shard: u32,
        query: &str,
        up_to: i64,
        after: Option<i64>,
        size: usize,
    ) -> Result<Vec<Hit>, RestError> {
        let want = if query.contains("city:x") { "x" } else { "y" };
        let mut hits: Vec<Hit> = self
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|d| {
                d.1 == shard && d.3 == want && d.2 <= up_to && after.is_none_or(|a| d.2 > a)
            })
            .map(|d| Hit {
                id: d.0.clone(),
                seq_no: d.2,
                primary_term: 1,
            })
            .collect();
        hits.sort_by_key(|h| h.seq_no);
        hits.truncate(size);
        Ok(hits)
    }
}

#[derive(Default)]
struct Findings(Mutex<Vec<(String, Doc)>>);

impl DocSink for Findings {
    fn index(&self, index: &str, docs: &[Doc]) -> Result<Vec<DocResult>, HostError> {
        let mut held = self.0.lock().unwrap();
        for d in docs {
            held.push((index.to_owned(), d.clone()));
        }
        Ok(docs
            .iter()
            .map(|d| DocResult {
                id: d.id.clone().unwrap_or_default(),
                status: 201,
            })
            .collect())
    }
}

#[test]
fn a_document_monitor_reports_documents_written_after_it_starts_once_each() {
    let r = rig();
    let blobs = Arc::clone(&r.store) as Arc<dyn BlobStore>;
    let docs = Arc::new(Docs::default());
    let sink = Arc::new(Findings::default());
    let service = AlertingService::new(&blobs, "")
        .with_matches(Arc::clone(&docs) as _)
        .with_history(Arc::clone(&sink) as _);
    docs.add("old", 0, 1, "x");
    let mut body = monitor("dm", true);
    body["monitor_type"] = json!("doc_level_monitor");
    body["inputs"] = json!([{"doc_level_input": {"description": "d", "indices": ["compat-alert-src"],
        "queries": [{"id": "q1", "name": "q1", "query": "city:x", "tags": []},
                    {"id": "q2", "name": "q2", "query": "city:y", "tags": ["t"]}]}}]);
    body["triggers"] = json!([{"document_level_trigger": {"id": "t", "name": "d1", "severity": "1",
        "condition": {"script": {"source": "query[tag=\"\"]", "lang": "painless"}}, "actions": []}}]);
    let (status, made) = call(&r, "POST", BASE, Some(&body));
    assert_eq!(status, 201, "{made}");
    let id = made["_id"].as_str().expect("id").to_owned();
    let stored = made["monitor"].clone();
    let run = |at: i64| {
        service
            .run_scheduled("_default_", &id, 1, &stored, at)
            .expect("a run")
    };
    // The first run marks the shard and reports the document that was there.
    run(1_000_000);
    assert!(
        sink.0.lock().unwrap().is_empty(),
        "a document from before it started"
    );
    docs.add("d1", 0, 2, "x");
    docs.add("d2", 0, 3, "y");
    run(1_300_000);
    let found = |sink: &Findings| -> Vec<(String, Vec<String>)> {
        let mut out: Vec<(String, Vec<String>)> = sink
            .0
            .lock()
            .unwrap()
            .iter()
            .map(|(_, d)| {
                let v: Value = serde_json::from_slice(&d.source).expect("json");
                let qs = v["queries"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|q| q["id"].as_str().unwrap().to_owned())
                    .collect();
                (v["related_doc_ids"][0].as_str().unwrap().to_owned(), qs)
            })
            .collect();
        out.sort();
        out
    };
    assert_eq!(
        found(&sink),
        vec![
            ("d1".to_owned(), vec!["q1".to_owned()]),
            ("d2".to_owned(), vec!["q2".to_owned()])
        ]
    );
    assert_eq!(
        sink.0.lock().unwrap()[0].0,
        ".opensearch-alerting-finding-history-write"
    );
    // Nothing new: nothing more; one new document: one more finding.
    run(1_600_000);
    assert_eq!(sink.0.lock().unwrap().len(), 2);
    docs.add("d3", 0, 4, "x");
    run(1_900_000);
    assert_eq!(sink.0.lock().unwrap().len(), 3);
    let (_, alerts) = call(&r, "GET", &format!("{BASE}/alerts?monitorId={id}"), None);
    assert_eq!(alerts["totalAlerts"], 0, "{alerts}");
}
