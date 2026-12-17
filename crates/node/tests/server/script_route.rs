//! docs/specs/stored-script-routes: store, read and remove scripts by id.

use crate::support;

use std::net::TcpListener;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_blob::{BlobStore, Emulator, S3Op};
use oss_format::DocKind;
use oss_mem::MemoryBudget;
use oss_meta::DocSet;
use oss_node::script_route::{ScriptService, routes};
use oss_rest::{Router, Server};

const BUF: usize = 1 << 16;
const PAINLESS: &str = r#"{"script":{"lang":"painless","source":"doc['n'].value * 2"}}"#;
const ACK: &str = r#"{"acknowledged":true}"#;

struct Rig {
    server: Server,
    store: Arc<Emulator>,
}

fn rig() -> Rig {
    let store = Arc::new(Emulator::new(1 << 28, 5));
    let blobs = Arc::clone(&store) as Arc<dyn BlobStore>;
    let service = Arc::new(ScriptService::new(&blobs, "", BUF).expect("service"));
    let router = routes(Router::new(), &service).expect("routes");
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let budget = MemoryBudget::new(&support::budget_config());
    let server =
        Server::start(listener, support::server_config(), router, &budget).expect("starts");
    Rig { server, store }
}

fn call(r: &Rig, method: &str, target: &str, body: Option<&str>) -> support::Reply {
    support::request(
        r.server.local_addr(),
        method,
        target,
        body.map(str::as_bytes),
    )
}

fn total(r: &Rig, op: S3Op) -> u64 {
    r.store.meter().count(op)
}

// AC-1
#[test]
fn a_script_is_put_read_replaced_and_deleted() {
    let r = rig();
    let put = call(&r, "PUT", "/_scripts/double", Some(PAINLESS));
    assert_eq!(
        (put.status, put.text().as_str()),
        (200, ACK),
        "{}",
        put.text()
    );
    let got = call(&r, "GET", "/_scripts/double", None);
    assert_eq!(got.status, 200);
    assert_eq!(
        got.text(),
        r#"{"_id":"double","found":true,"script":{"lang":"painless","source":"doc['n'].value * 2"}}"#
    );
    let again = r#"{"script":{"lang":"mustache","source":"{\"q\":1}","options":{"content_type":"application/json"}}}"#;
    assert_eq!(
        call(&r, "POST", "/_scripts/double", Some(again)).status,
        200
    );
    let got = call(&r, "GET", "/_scripts/double", None);
    assert_eq!(
        got.text(),
        r#"{"_id":"double","found":true,"script":{"lang":"mustache","source":"{\"q\":1}","options":{"content_type":"application/json"}}}"#
    );
    // The stored bytes are the Java's form.
    let docs = DocSet::new(
        Arc::clone(&r.store) as Arc<dyn BlobStore>,
        "",
        DocKind::StoredScript,
    )
    .expect("set");
    let mut marker = vec![0u8; BUF];
    let mut body = vec![0u8; BUF];
    let n = docs
        .get("double", &mut marker, &mut body)
        .expect("read")
        .expect("there");
    assert_eq!(
        std::str::from_utf8(&body[..n]).expect("utf8"),
        r#"{"script":{"lang":"mustache","source":"{\"q\":1}","options":{"content_type":"application/json"}}}"#
    );
    let del = call(&r, "DELETE", "/_scripts/double", None);
    assert_eq!((del.status, del.text().as_str()), (200, ACK));
    assert_eq!(call(&r, "GET", "/_scripts/double", None).status, 404);
}

// AC-2
// AC-6
#[test]
fn an_object_source_is_stored_as_json_text() {
    let r = rig();
    let body =
        r#"{"script":{"lang":"mustache","source":{"query":{"match":{"t":"{{q}}"}},"size": 3}}}"#;
    assert_eq!(call(&r, "PUT", "/_scripts/obj", Some(body)).status, 200);
    let want = r#"{"_id":"obj","found":true,"script":{"lang":"mustache","source":"{\"query\":{\"match\":{\"t\":\"{{q}}\"}},\"size\":3}","options":{"content_type":"application/json; charset=UTF-8"}}}"#;
    assert_eq!(call(&r, "GET", "/_scripts/obj", None).text(), want);
    // A content type written after the source wins, as in core.
    let later = r#"{"script":{"lang":"mustache","source":{"a":1},"options":{"content_type":"text/plain"}}}"#;
    assert_eq!(call(&r, "PUT", "/_scripts/obj", Some(later)).status, 200);
    let got = call(&r, "GET", "/_scripts/obj", None).text();
    assert!(got.contains(r#""source":"{\"a\":1}""#), "{got}");
    assert!(got.contains(r#""content_type":"text/plain""#), "{got}");
    // An empty object is a non-empty text, and an array is still refused.
    let array = r#"{"script":{"lang":"mustache","source":[1]}}"#;
    assert_eq!(call(&r, "PUT", "/_scripts/arr", Some(array)).status, 400);
}

#[test]
fn a_missing_script_is_404() {
    let r = rig();
    let got = call(&r, "GET", "/_scripts/nope", None);
    assert_eq!(got.status, 404);
    assert_eq!(got.text(), r#"{"_id":"nope","found":false}"#);
    assert_eq!(call(&r, "DELETE", "/_scripts/nope", None).status, 404);
}

// AC-3
#[test]
fn a_script_the_java_stored_reads_through_the_route() {
    let r = rig();
    let docs = DocSet::new(
        Arc::clone(&r.store) as Arc<dyn BlobStore>,
        "",
        DocKind::StoredScript,
    )
    .expect("set");
    let mut marker = vec![0u8; BUF];
    docs.put("fromjava", PAINLESS.as_bytes(), false, &mut marker)
        .expect("put");
    let got = call(&r, "GET", "/_scripts/fromjava", None);
    assert_eq!(got.status, 200, "{}", got.text());
    assert!(got.text().contains(r#""found":true"#));
}

// AC-4
#[test]
fn what_is_not_supported_is_refused_and_stores_nothing() {
    let r = rig();
    let refused = |target: &str, body: &str, status: u16| {
        let reply = call(&r, "PUT", target, Some(body));
        assert_eq!(reply.status, status, "{target} {body}: {}", reply.text());
    };
    refused("/_scripts/x/score", PAINLESS, 501);
    refused("/_scripts/_x", PAINLESS, 501);
    refused(
        "/_scripts/x",
        r#"{"script":{"lang":"ruby","source":"1"}}"#,
        400,
    );
    refused(
        "/_scripts/x",
        r#"{"script":{"lang":"painless","source":""}}"#,
        400,
    );
    refused("/_scripts/x", r#"{"script":{"lang":"painless"}}"#, 400);
    refused("/_scripts/x", r#"{"script":{"source":"1"}}"#, 400);
    refused("/_scripts/x", r#"{"nope":1}"#, 400);
    refused("/_scripts/x", "[1]", 400);
    refused(
        "/_scripts/x",
        r#"{"script":{"lang":"painless","source":"1","options":{"bad":"x"}}}"#,
        400,
    );
    let big = format!(
        r#"{{"script":{{"lang":"painless","source":"{}"}}}}"#,
        "a".repeat(65_536)
    );
    refused("/_scripts/x", &big, 400);
    assert_eq!(call(&r, "GET", "/_scripts/x", None).status, 404);
}

// AC-5
#[test]
fn the_requests_are_the_document_sets() {
    let r = rig();
    assert_eq!(call(&r, "PUT", "/_scripts/a", Some(PAINLESS)).status, 200);
    assert_eq!((total(&r, S3Op::Get), total(&r, S3Op::Put)), (1, 2));
    assert_eq!(call(&r, "GET", "/_scripts/a", None).status, 200);
    assert_eq!(total(&r, S3Op::Get), 3);
    assert_eq!(total(&r, S3Op::List), 0);
}

#[test]
fn script_discovery_reports_the_enabled_languages_and_context_methods() {
    let _switch = support::PAINLESS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    use oss_reader::painless_switch::set_native_compile;
    let r = rig();
    let before = S3Op::ALL.map(|op| total(&r, op));
    // Native compile off. The switch is process-wide, and a node booting in
    // another test of this binary sets it from its config without this lock
    // (on by default, off in some), so the switch read before or after a
    // request does not say which answer the route gave. Each answer says so
    // itself: only the one for native compile on names `on_only`.
    let off = |target: &str, on_only: &str| {
        let until = Instant::now() + Duration::from_secs(60);
        loop {
            set_native_compile(false);
            let reply = call(&r, "GET", target, None);
            if reply.status != 200 || !reply.text().contains(on_only) {
                return reply;
            }
            assert!(
                Instant::now() < until,
                "{target}: the switch never stayed off"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let languages = off("/_script_language?human=true", "\"painless\"");
    // A context only Painless runs.
    let contexts = off("/_script_context", "\"aggs_init\"");
    assert_eq!(languages.status, 200, "{}", languages.text());
    let languages: serde_json::Value =
        serde_json::from_slice(&languages.body).expect("language description");
    assert_eq!(
        languages["types_allowed"],
        serde_json::json!(["inline", "stored"])
    );
    let enabled = languages["language_contexts"]
        .as_array()
        .expect("languages");
    assert_eq!(enabled[0]["language"], "expression");
    assert_eq!(
        enabled[0]["contexts"],
        serde_json::json!(["field", "number_sort", "score"])
    );
    assert_eq!(
        enabled[2],
        serde_json::json!({"language":"mustache","contexts":["template"]})
    );

    assert_eq!(contexts.status, 200, "{}", contexts.text());
    let contexts: serde_json::Value =
        serde_json::from_slice(&contexts.body).expect("context descriptions");
    let contexts = contexts["contexts"].as_array().expect("contexts");
    let score = contexts
        .iter()
        .find(|ctx| ctx["name"] == "score")
        .expect("score context");
    assert_eq!(
        score["methods"][0],
        serde_json::json!({
            "name":"execute","return_type":"double",
            "params":[{"type":"org.opensearch.script.ScoreScript$ExplanationHolder","name":"explanation"}]
        })
    );
    for engine in enabled {
        for name in engine["contexts"].as_array().expect("language contexts") {
            assert!(contexts.iter().any(|ctx| ctx["name"] == *name), "{name}");
        }
    }
    for endpoint in ["/_script_language", "/_script_context"] {
        let unknown = call(&r, "GET", &format!("{endpoint}?bogus=true"), None);
        assert_eq!(unknown.status, 400, "{}", unknown.text());
        assert!(unknown.text().contains("unrecognized parameter: [bogus]"));
    }
    assert_eq!(S3Op::ALL.map(|op| total(&r, op)), before);
}

#[test]
fn script_discovery_reports_the_assembled_ingest_and_alerting_capabilities() {
    use oss_reader::painless_switch::{native_compile, set_native_compile};

    struct RestoreCompiler(bool);
    impl Drop for RestoreCompiler {
        fn drop(&mut self) {
            set_native_compile(self.0);
        }
    }

    let _switch = support::PAINLESS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let _restore = RestoreCompiler(native_compile());
    set_native_compile(true);
    for ingest_pipelines in [false, true] {
        let config = oss_node::assemble::Config {
            ingest_pipelines,
            ..crate::assemble::config()
        };
        let (node, _) = crate::assemble::start_with(config, 32 << 20);
        let call = |target| {
            let reply = support::request(node.addr(), "GET", target, None);
            assert_eq!(reply.status, 200, "{target}: {}", reply.text());
            serde_json::from_slice::<serde_json::Value>(&reply.body).expect("discovery")
        };
        let languages = call("/_script_language");
        let painless = languages["language_contexts"]
            .as_array()
            .expect("languages")
            .iter()
            .find(|item| item["language"] == "painless")
            .expect("painless");
        let contexts = painless["contexts"].as_array().expect("contexts");
        assert_eq!(
            contexts.iter().any(|name| name == "ingest"),
            ingest_pipelines
        );
        assert!(contexts.iter().any(|name| name == "trigger"));
        let descriptions = call("/_script_context");
        let contexts = descriptions["contexts"].as_array().expect("descriptions");
        assert_eq!(
            contexts.iter().any(|ctx| ctx["name"] == "ingest"),
            ingest_pipelines
        );
        let trigger = contexts
            .iter()
            .find(|ctx| ctx["name"] == "trigger")
            .expect("trigger");
        assert_eq!(trigger["methods"][0]["params"][0]["name"], "ctx");
        assert_eq!(
            trigger["methods"][0]["params"][0]["type"],
            "org.opensearch.alerting.script.QueryLevelTriggerExecutionContext",
        );
    }
}
