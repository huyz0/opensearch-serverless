//! Native English tokens, distinct extension pins and store cost through real HTTP.

#![cfg(feature = "reader")]
#[path = "english_analyze_rig/core.rs"]
mod core;
#[path = "english_analyze_rig/mod.rs"]
mod rig;
mod support;

use oss_blob::{BlobStore, S3Op};
use oss_ext::pin::{Pin, ResolvedLimits, render};
use oss_node::search_modules::ModuleOpener;
use oss_reader::pinned::PinnedTokens;
use serde_json::{Value, json};
use std::sync::Arc;

fn call(rig: &rig::Rig, method: &str, path: &str, body: &Value) -> support::Reply {
    support::request(
        rig.server.local_addr(),
        method,
        path,
        Some(body.to_string().as_bytes()),
    )
}

fn counts(rig: &rig::Rig) -> [u64; 7] {
    S3Op::ALL.map(|op| rig.store.store().meter().count(op))
}

fn terms(reply: &support::Reply) -> Vec<String> {
    let body: Value = serde_json::from_str(&reply.text()).unwrap();
    body["tokens"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["token"].as_str().unwrap().to_owned())
        .collect()
}

// docs/specs/native-english-analyze AC-1 and AC-4
#[test]
fn native_english_keeps_offsets_stop_gaps_and_stemming_through_get_and_post() {
    let rig = rig::rig(Some("{}"), 8 << 20);
    let query = json!({"analyzer":"english","text":"The runner's ponies are running quickly"});
    let before = counts(&rig);
    let bytes = rig.store.store().meter().bytes_read();
    let first = call(&rig, "POST", "/_analyze", &query);
    assert_eq!(first.status, 200, "{}", first.text());
    assert_eq!(terms(&first), ["runner", "poni", "run", "quickli"]);
    let body: Value = serde_json::from_str(&first.text()).unwrap();
    let positions: Vec<_> = body["tokens"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["position"].as_i64().unwrap())
        .collect();
    let offsets: Vec<_> = body["tokens"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| {
            (
                t["start_offset"].as_i64().unwrap(),
                t["end_offset"].as_i64().unwrap(),
            )
        })
        .collect();
    assert_eq!(positions, [1, 2, 4, 5]);
    assert_eq!(offsets, [(4, 12), (13, 19), (24, 31), (32, 39)]);
    assert!(
        body["tokens"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["type"] == "<ALPHANUM>")
    );
    let get = call(&rig, "GET", "/_analyze", &query);
    assert_eq!((get.status, get.text()), (200, first.text()));
    assert_eq!(counts(&rig), before);
    assert_eq!(rig.store.store().meter().bytes_read(), bytes);

    let cold = counts(&rig);
    let cold_bytes = rig.store.store().meter().bytes_read();
    let indexed = call(&rig, "POST", "/english/_analyze", &query);
    assert_eq!((indexed.status, indexed.text()), (200, first.text()));
    // Empty-index metadata/open cost; no segment diagnostics enter this fixture.
    assert_eq!(
        counts(&rig)
            .into_iter()
            .zip(cold)
            .map(|(after, before)| after.saturating_sub(before))
            .collect::<Vec<_>>(),
        [2, 1, 0, 0, 0, 0, 0]
    );
    assert_eq!(
        rig.store
            .store()
            .meter()
            .bytes_read()
            .saturating_sub(cold_bytes),
        364
    );
    let warm = counts(&rig);
    let warm_bytes = rig.store.store().meter().bytes_read();
    let again = call(&rig, "GET", "/english/_analyze", &query);
    assert_eq!((again.status, again.text()), (200, first.text()));
    assert_eq!(counts(&rig), warm);
    assert_eq!(rig.store.store().meter().bytes_read(), warm_bytes);
}

// docs/specs/native-english-analyze AC-1 and AC-5
#[test]
fn native_english_retains_multivalue_gaps_and_refuses_unknown_indices() {
    let rig = rig::rig(Some("{}"), 8 << 20);
    let body = json!({"analyzer":"english","text":["the runners","jumped"]});
    for (path, position) in [("/_analyze", 2), ("/english/_analyze", 102)] {
        let reply = call(&rig, "POST", path, &body);
        assert_eq!(reply.status, 200, "{}", reply.text());
        assert_eq!(terms(&reply), ["runner", "jump"]);
        let value: Value = serde_json::from_str(&reply.text()).unwrap();
        assert_eq!(value["tokens"][0]["position"], 1);
        assert_eq!(value["tokens"][1]["position"], position);
    }
    assert_eq!(call(&rig, "POST", "/missing/_analyze", &body).status, 404);
}

struct TokensOnly(bool);
impl PinnedTokens for TokensOnly {
    fn modules(&self) -> Vec<(String, Arc<dyn oss_ext::analyzer::Analyze>)> {
        vec![("ext_english".into(), Arc::new(IndexerMarker))]
    }
    fn tokens(&self, analyzer: &str, text: &str) -> Result<Vec<oss_ext::analyzer::Token>, String> {
        assert_eq!(analyzer, "ext_english");
        if self.0 {
            return Err("declared extension pin is unavailable".into());
        }
        Ok(vec![oss_ext::analyzer::Token {
            term: "pinned_english".into(),
            start: 0,
            end: u32::try_from(text.len()).unwrap(),
            increment: 1,
        }])
    }
}
struct IndexerMarker;
impl oss_ext::analyzer::Analyze for IndexerMarker {
    fn analyze(&self, _: &str) -> Result<Vec<oss_ext::analyzer::Token>, oss_ext::CallError> {
        panic!("analyze HTTP uses query tokens, not the indexer module");
    }
}
struct Loader(bool);
impl ModuleOpener for Loader {
    fn open(
        &self,
        _: &str,
        pins: Vec<(Pin, ResolvedLimits)>,
    ) -> Result<Arc<dyn PinnedTokens>, String> {
        assert_eq!(pins.len(), 1);
        assert_eq!(pins[0].0.name, "ext_english");
        Ok(Arc::new(TokensOnly(self.0)))
    }
}

fn settings_for(name: &str) -> String {
    let pins = [(
        Pin {
            name: name.into(),
            module: "f".repeat(64),
            version: 1,
        },
        ResolvedLimits {
            fuel: 50_000_000,
            memory_bytes: 16 << 20,
            deadline_ms: 100,
        },
    )];
    let values: serde_json::Map<String, Value> = render(&pins)
        .into_iter()
        .map(|(k, v)| (k, Value::String(v)))
        .collect();
    Value::Object(values).to_string()
}

// docs/specs/native-english-analyze AC-2
#[test]
fn native_english_keeps_valid_extension_pins_distinct_and_never_substitutes_their_tokens() {
    for unavailable in [false, true] {
        let rig = rig::rig(Some(&settings_for("ext_english")), 8 << 20);
        assert!(rig.service.set_modules(Arc::new(Loader(unavailable))));
        let reply = call(
            &rig,
            "POST",
            "/english/_analyze",
            &json!({"analyzer":"ext_english","text":"Running"}),
        );
        if unavailable {
            assert_eq!(reply.status, 503, "{}", reply.text());
            assert!(
                reply
                    .text()
                    .contains("declared extension pin is unavailable"),
                "{}",
                reply.text()
            );
        } else {
            assert_eq!(reply.status, 200, "{}", reply.text());
            assert_eq!(terms(&reply), ["pinned_english"]);
            let native = call(
                &rig,
                "POST",
                "/english/_analyze",
                &json!({"analyzer":"english","text":"Running"}),
            );
            assert_eq!(native.status, 200, "{}", native.text());
            assert_eq!(terms(&native), ["run"]);
        }
    }
    let rig = rig::rig(Some(&settings_for("ext_english")), 8 << 20);
    let reply = call(
        &rig,
        "POST",
        "/english/_analyze",
        &json!({"analyzer":"ext_english","text":"Running"}),
    );
    assert_eq!(reply.status, 503, "{}", reply.text());
}

// docs/specs/native-english-analyze AC-3
#[test]
fn english_setup_refuses_a_small_request_pool_and_standard_analysis_still_works() {
    let rig = rig::rig(None, 48 << 10);
    let reply = call(
        &rig,
        "POST",
        "/_analyze",
        &json!({"analyzer":"english","text":"Running"}),
    );
    assert_eq!(reply.status, 429, "{}", reply.text());
    let standard = call(&rig, "POST", "/_analyze", &json!({"text":"Running"}));
    assert_eq!(standard.status, 200, "{}", standard.text());
    assert_eq!(terms(&standard), ["running"]);
    assert_eq!(counts(&rig), [0; 7]);
    assert_eq!(rig.store.store().meter().bytes_read(), 0);
}

// docs/specs/native-english-analyze AC-1 and AC-5
#[test]
fn english_http_matches_the_java_token_oracle_including_utf16_and_trailing_stops() {
    let rig = rig::rig(Some("{}"), 8 << 20);
    let fixtures = include_str!("../../../fixtures/analyze-english/java-lucene-10.4.0.jsonl");
    for line in fixtures.lines() {
        let expected: Value = serde_json::from_str(line).unwrap();
        let path = if expected["gap"] == 100 {
            "/english/_analyze"
        } else {
            "/_analyze"
        };
        let body = json!({"analyzer":"english","text":expected["text"]});
        for method in ["GET", "POST"] {
            let reply = call(&rig, method, path, &body);
            assert_eq!(reply.status, 200, "{}: {}", expected["case"], reply.text());
            let actual: Value = serde_json::from_str(&reply.text()).unwrap();
            assert_eq!(
                actual["tokens"], expected["tokens"],
                "{} {method}",
                expected["case"]
            );
        }
    }
}

// docs/specs/native-english-analyze AC-5
#[test]
fn english_obeys_the_existing_token_limit_at_and_one_past_the_boundary() {
    let rig = rig::rig(None, 8 << 20);
    for (count, status) in [(10_000, 200), (10_001, 500)] {
        let body = json!({"analyzer":"english","text":"running ".repeat(count)});
        let reply = call(&rig, "POST", "/_analyze", &body);
        assert_eq!(reply.status, status, "{}", reply.text());
        if status == 200 {
            let actual: Value = serde_json::from_str(&reply.text()).unwrap();
            assert_eq!(actual["tokens"].as_array().unwrap().len(), count);
        } else {
            assert!(
                reply.text().contains("illegal_state_exception"),
                "{}",
                reply.text()
            );
            assert!(
                reply.text().contains("maximum of [10000]"),
                "{}",
                reply.text()
            );
        }
    }
    assert_eq!(rig.service.open_indexes(), 0);
    assert_eq!(counts(&rig), [0; 7]);
    assert_eq!(rig.store.store().meter().bytes_read(), 0);
}

// docs/specs/native-core-analyze AC-1
#[test]
fn native_core_analysis_matches_stock_rest_through_get_and_post() {
    let rig = rig::rig(Some("{}"), 8 << 20);
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../fixtures/compat/lexical-core/analyzers.json"
    ))
    .unwrap();
    assert_eq!(fixture["recorded_from"]["version"], "3.10.0");
    let mut replayed = 0_usize;
    for step in fixture["steps"].as_array().unwrap() {
        let request = &step["request"];
        let path = request["path"].as_str().unwrap();
        if !path.ends_with("/_analyze") {
            continue;
        }
        let path = if path == "/_analyze" {
            path
        } else {
            "/english/_analyze"
        };
        let reply = call(
            &rig,
            request["method"].as_str().unwrap(),
            path,
            &request["body"],
        );
        assert_eq!(reply.status, 200, "{}: {}", step["name"], reply.text());
        let actual: Value = serde_json::from_str(&reply.text()).unwrap();
        assert_eq!(actual, step["response"]["body"], "{}", step["name"]);
        replayed = replayed.saturating_add(1);
    }
    assert_eq!(replayed, 48);
}
