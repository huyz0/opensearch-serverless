//! docs/specs/alerting-workflow-chain: a delegate that chains its findings
//! from an earlier document-level delegate keeps, per index, the documents
//! that delegate matched in the same run.

use crate::alerting_fake::{Fake, NoSearch};
use crate::alerting_routes::{BASE, call, monitor, rig_service, send};
use crate::alerting_stock::replay_with;

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use oss_coordinator::docs::by_query::Hit;
use oss_node::shard_matches::ShardMatches;
use oss_rest::RestError;
use serde_json::{Value, json};

const WORKFLOWS: &str = "/_plugins/_alerting/workflows";
const ONE: &str = "chain-one";
const TWO: &str = "chain-two";

/// A document of the two indices: index, id, sequence number, and the
/// `a`/`b` flags a stored query matches by.
type Doc = (String, String, i64, bool, bool);

#[derive(Default)]
struct Store(Mutex<Vec<Doc>>);

impl Store {
    fn add(&self, index: &str, id: &str, a: bool, b: bool) {
        let mut held = self.0.lock().unwrap();
        let seq = i64::try_from(held.iter().filter(|d| d.0 == index).count())
            .unwrap()
            .saturating_add(1);
        held.push((index.to_owned(), id.to_owned(), seq, a, b));
    }
}

impl ShardMatches for Store {
    fn newest(&self, index: &str, _: u32, _: &str) -> Result<Option<i64>, RestError> {
        let held = self.0.lock().unwrap();
        Ok(held.iter().filter(|d| d.0 == index).map(|d| d.2).max())
    }

    fn page(
        &self,
        index: &str,
        _: u32,
        query: &str,
        up_to: i64,
        after: Option<i64>,
        size: usize,
    ) -> Result<Vec<Hit>, RestError> {
        let held = self.0.lock().unwrap();
        let mut hits: Vec<Hit> = held
            .iter()
            .filter(|d| d.0 == index && d.2 <= up_to && after.is_none_or(|a| d.2 > a))
            .filter(|d| {
                if query.contains("a:y") {
                    d.3
                } else if query.contains("b:y") {
                    d.4
                } else {
                    false
                }
            })
            .map(|d| Hit {
                id: d.1.clone(),
                seq_no: d.2,
                primary_term: 1,
            })
            .collect();
        hits.sort_by_key(|h| h.seq_no);
        hits.truncate(size);
        Ok(hits)
    }
}

struct World {
    r: crate::alerting_routes::Rig,
    store: Arc<Store>,
}

fn world() -> World {
    let store = Arc::new(Store::default());
    let r = rig_service(|s| {
        s.with_search(Arc::new(NoSearch))
            .with_matches(Arc::clone(&store) as _)
    });
    for index in [ONE, TWO] {
        assert_eq!(
            send(
                r.server.local_addr(),
                "PUT",
                &format!("/{index}"),
                None,
                None
            )
            .0,
            200
        );
    }
    // A shard is marked at its newest document on a monitor's first run.
    store.add(ONE, "old1", false, false);
    store.add(TWO, "old2", false, false);
    World { r, store }
}

fn doc_monitor(name: &str, query: &str, indices: &[&str]) -> Value {
    let mut m = monitor(name, false);
    m["monitor_type"] = json!("doc_level_monitor");
    m["inputs"] = json!([{"doc_level_input": {"description": "d", "indices": indices,
        "queries": [{"id": format!("q-{name}"), "name": "q", "query": query, "tags": []}]}}]);
    m["triggers"] = json!([{"document_level_trigger": {"id": format!("t-{name}"), "name": "t",
        "severity": "1", "condition": {"script": {"source": "query[tag=\"\"]", "lang": "painless"}},
        "actions": []}}]);
    m
}

fn workflow(name: &str, delegates: Value) -> Value {
    json!({"name": name, "enabled": false, "workflow_type": "composite",
        "schedule": {"period": {"interval": 1, "unit": "MINUTES"}},
        "inputs": [{"composite_input": {"sequence": {"delegates": delegates}}}],
        "triggers": []})
}

impl World {
    fn made(&self, path: &str, body: &Value) -> String {
        let (status, answer) = call(&self.r, "POST", path, Some(body));
        assert_eq!(status, 201, "{answer}");
        answer["_id"].as_str().unwrap().to_owned()
    }

    fn monitor(&self, name: &str, query: &str, indices: &[&str]) -> String {
        self.made(BASE, &doc_monitor(name, query, indices))
    }

    /// A workflow of `ids` in order; `chain` is `(delegate, source)` by position.
    fn workflow(&self, name: &str, ids: &[&String], chain: &[(usize, usize)]) -> String {
        let delegates: Vec<Value> = ids
            .iter()
            .enumerate()
            .map(|(at, id)| {
                let mut d = json!({"order": at.saturating_add(1), "monitor_id": id});
                if let Some((_, from)) = chain.iter().find(|(to, _)| *to == at) {
                    d["chained_monitor_findings"] = json!({"monitor_id": ids[*from]});
                }
                d
            })
            .collect();
        self.made(WORKFLOWS, &workflow(name, json!(delegates)))
    }

    /// The documents delegate `at` of a run matched, as `id|index`.
    fn run(&self, id: &str) -> Vec<BTreeSet<String>> {
        let (status, ran) = call(
            &self.r,
            "POST",
            &format!("{WORKFLOWS}/{id}/_execute"),
            Some(&json!({})),
        );
        assert_eq!(status, 200, "{ran}");
        ran["monitor_run_results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| matched(&m["input_results"]["results"][0]))
            .collect()
    }
}

/// The documents a run's `results[0]` lists under its queries, as `id|index`.
fn matched(results: &Value) -> BTreeSet<String> {
    results
        .as_object()
        .unwrap()
        .values()
        .flat_map(|docs| docs.as_array().unwrap())
        .map(|d| d.as_str().unwrap().to_owned())
        .collect()
}

fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

// AC-3, AC-4
#[test]
fn a_chained_delegate_keeps_only_the_documents_its_source_matched() {
    let w = world();
    let (da, db) = (
        w.monitor("da", "a:y", &[ONE]),
        w.monitor("db", "b:y", &[ONE]),
    );
    let (da2, db2) = (
        w.monitor("da2", "a:y", &[ONE]),
        w.monitor("db2", "b:y", &[ONE]),
    );
    let chained = w.workflow("chained", &[&da, &db], &[(1, 0)]);
    let plain = w.workflow("plain", &[&da2, &db2], &[]);
    // The first run of each starts its checkpoints.
    w.run(&chained);
    w.run(&plain);
    w.store.add(ONE, "e1", true, true);
    w.store.add(ONE, "e2", true, false);
    w.store.add(ONE, "e3", false, true);
    assert_eq!(
        w.run(&chained),
        vec![
            set(&["e1|chain-one", "e2|chain-one"]),
            set(&["e1|chain-one"])
        ]
    );
    assert_eq!(
        w.run(&plain),
        vec![
            set(&["e1|chain-one", "e2|chain-one"]),
            set(&["e1|chain-one", "e3|chain-one"])
        ]
    );
}

// AC-4
#[test]
fn a_source_with_no_matches_in_an_index_leaves_that_index_alone() {
    let w = world();
    let (dx, dy) = (
        w.monitor("dx", "a:y", &[ONE, TWO]),
        w.monitor("dy", "b:y", &[ONE, TWO]),
    );
    let (dn, dz) = (
        w.monitor("dn", "a:zzz", &[ONE]),
        w.monitor("dz", "b:y", &[ONE]),
    );
    let across = w.workflow("across", &[&dx, &dy], &[(1, 0)]);
    let nothing = w.workflow("nothing", &[&dn, &dz], &[(1, 0)]);
    w.run(&across);
    w.run(&nothing);
    w.store.add(ONE, "k1", true, true);
    w.store.add(ONE, "k2", false, true);
    w.store.add(TWO, "m1", false, true);
    w.store.add(TWO, "m2", false, true);
    assert_eq!(
        w.run(&across)[1],
        set(&["k1|chain-one", "m1|chain-two", "m2|chain-two"]),
        "narrowed where the source matched, not where it did not"
    );
    assert_eq!(
        w.run(&nothing)[1],
        set(&["k1|chain-one", "k2|chain-one"]),
        "a source that matched nothing narrows nothing"
    );
}

// AC-3
#[test]
fn a_chain_the_node_does_not_serve_is_refused_when_the_workflow_is_put() {
    let w = world();
    let (da, db) = (
        w.monitor("da", "a:y", &[ONE]),
        w.monitor("db", "b:y", &[ONE]),
    );
    let query = w.made(BASE, &monitor("q", false));
    let mut several = workflow(
        "several",
        json!([{"order": 1, "monitor_id": da},
               {"order": 2, "monitor_id": db,
                "chained_monitor_findings": {"monitor_id": da, "monitor_ids": ["x"]}}]),
    );
    let (status, answer) = call(&w.r, "POST", WORKFLOWS, Some(&several));
    assert_eq!(status, 501, "{answer}");
    several["inputs"][0]["composite_input"]["sequence"]["delegates"][1]["chained_monitor_findings"] =
        json!({"monitor_id": da});
    several["inputs"][0]["composite_input"]["sequence"]["delegates"][1]["monitor_id"] =
        json!(query);
    let (status, answer) = call(&w.r, "POST", WORKFLOWS, Some(&several));
    assert_eq!(status, 501, "a query-level delegate: {answer}");
    let (status, made) = call(
        &w.r,
        "POST",
        WORKFLOWS,
        Some(&workflow(
            "ok",
            json!([{"order": 1, "monitor_id": da},
                   {"order": 2, "monitor_id": db, "chained_monitor_findings": {"monitor_id": da}}]),
        )),
    );
    assert_eq!(status, 201, "{made}");
    assert_eq!(
        made["workflow"]["inputs"][0]["composite_input"]["sequence"]["delegates"][1]["chained_monitor_findings"],
        json!({"monitor_id": da, "monitor_ids": []})
    );
}

/// The documents of the recording's first index.
const SETUP: &str = concat!(
    "{\"index\":{\"_id\":\"d1\"}}\n{\"a\":\"y\",\"b\":\"y\",\"c\":\"n\"}\n",
    "{\"index\":{\"_id\":\"d2\"}}\n{\"a\":\"y\",\"b\":\"n\",\"c\":\"n\"}\n",
    "{\"index\":{\"_id\":\"d3\"}}\n{\"a\":\"n\",\"b\":\"y\",\"c\":\"n\"}\n",
);

fn all(_: usize) -> bool {
    true
}

/// Steps 22 and 24 put and read a workflow whose chained delegate is a
/// query-level monitor, which this node refuses (spec Gaps); 25 and 29 run
/// it. Step 26 starts a delegate's context in a workflow of its own in the
/// plugin, where this node continues the monitor's one checkpoint (spec
/// Gaps). Every other step, puts, refusals and runs, replays.
const GAPS: &[usize] = &[22, 24, 25, 26, 29];

// AC-1, AC-2, AC-4, AC-5
#[test]
fn the_stock_chain_recording_replays_with_only_the_listed_gaps() {
    let fake = Arc::new(Fake::default());
    fake.bulk("compat-chain-src", SETUP);
    let r = rig_service(|s| {
        s.with_search(Arc::new(NoSearch))
            .with_matches(Arc::clone(&fake) as _)
    });
    let add = |index: &str, raw: &str| fake.bulk(index, raw);
    let found = replay_with(
        "alerting-workflow-chain.json",
        all,
        r,
        &["compat-chain-src", "compat-chain-two"],
        Some(&add),
    );
    let mut steps: Vec<usize> = found
        .iter()
        .filter_map(|d| d.strip_prefix("step ")?.split(' ').next()?.parse().ok())
        .collect();
    steps.dedup();
    assert_eq!(steps, GAPS, "{}", found.join("\n"));
}

// AC-4
#[test]
fn a_chain_runs_through_three_delegates_and_in_a_dry_run() {
    let w = world();
    let ids: Vec<String> = [("da", "a:y"), ("db", "b:y"), ("dc", "b:y")]
        .iter()
        .map(|(n, q)| w.monitor(n, q, &[ONE]))
        .collect();
    let flow = w.workflow("three", &[&ids[0], &ids[1], &ids[2]], &[(1, 0), (2, 1)]);
    w.run(&flow);
    w.store.add(ONE, "e1", true, true);
    w.store.add(ONE, "e2", true, true);
    w.store.add(ONE, "e3", false, true);
    // dc keeps what db kept, not what db alone would have matched: a dry
    // run chains the same way and moves no checkpoint.
    let (status, dry) = call(
        &w.r,
        "POST",
        &format!("{WORKFLOWS}/{flow}/_execute?dryrun=true"),
        Some(&json!({})),
    );
    assert_eq!(status, 200, "{dry}");
    let keys = |run: &Value, n: usize| {
        matched(&run["monitor_run_results"][n]["input_results"]["results"][0])
    };
    assert_eq!(keys(&dry, 2), set(&["e1|chain-one", "e2|chain-one"]));
    assert_eq!(w.run(&flow)[2], set(&["e1|chain-one", "e2|chain-one"]));
}

// AC-4
#[test]
fn narrowing_comes_before_the_cut_of_a_run_that_matched_too_many() {
    let w = world();
    let (da, db) = (
        w.monitor("da", "a:y", &[ONE]),
        w.monitor("db", "b:y", &[ONE]),
    );
    let flow = w.workflow("many", &[&da, &db], &[(1, 0)]);
    w.run(&flow);
    for n in 0..10_050 {
        w.store.add(ONE, &format!("b{n:05}"), false, true);
    }
    w.store.add(ONE, "late", true, true);
    let ran = w.run(&flow);
    assert_eq!(
        ran[1],
        set(&["late|chain-one"]),
        "the one document the source matched"
    );
}

// AC-3
#[test]
fn a_monitor_edited_since_the_put_refuses_the_run_before_anything_runs() {
    let w = world();
    let (da, db) = (
        w.monitor("da", "a:y", &[ONE]),
        w.monitor("db", "b:y", &[ONE]),
    );
    let flow = w.workflow("edited", &[&da, &db], &[(1, 0)]);
    w.run(&flow);
    let mut query = monitor("db", false);
    query["name"] = json!("db");
    let (status, put) = call(&w.r, "PUT", &format!("{BASE}/{db}"), Some(&query));
    assert_eq!(status, 200, "{put}");
    w.store.add(ONE, "e1", true, true);
    let (status, ran) = call(
        &w.r,
        "POST",
        &format!("{WORKFLOWS}/{flow}/_execute"),
        Some(&json!({})),
    );
    assert_eq!(status, 501, "{ran}");
    // The source did not run either: its checkpoint still waits for e1.
    let (status, again) = call(
        &w.r,
        "POST",
        &format!("{WORKFLOWS}/{flow}/_execute?dryrun=true"),
        Some(&json!({})),
    );
    assert_eq!(status, 501, "{again}");
    let (_, plain) = call(
        &w.r,
        "POST",
        &format!("{BASE}/{da}/_execute?dryrun=true"),
        Some(&json!({})),
    );
    assert!(
        plain["input_results"]["results"][0]
            .to_string()
            .contains("e1"),
        "{plain}"
    );
}
