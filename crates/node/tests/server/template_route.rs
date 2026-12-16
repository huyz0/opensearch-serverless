//! `_index_template` and `_component_template` over a node's document sets
//! (docs/specs/template-routes/SPEC.md).

use crate::support;

use std::net::TcpListener;
use std::sync::Arc;

use oss_blob::{BlobStore, Emulator, S3Op};
use oss_mem::MemoryBudget;
use oss_node::template_route::{TemplateService, wired};
use oss_rest::{Router, Server};

#[path = "template_route/stored_checks.rs"]
mod stored_checks;

const BUF: usize = 1 << 16;
const LOGS: &str = r#"{"index_patterns":["logs-*"],"priority":5}"#;

struct Rig {
    server: Server,
    store: Arc<Emulator>,
}

fn rig() -> Rig {
    let store = Arc::new(Emulator::new(1 << 28, 5));
    let blobs = Arc::clone(&store) as Arc<dyn BlobStore>;
    let service = Arc::new(TemplateService::new(&blobs, "", BUF).expect("service"));
    let router = wired(Router::new(), Some(service)).expect("routes");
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

fn text(r: &support::Reply) -> String {
    String::from_utf8_lossy(&r.body).into_owned()
}

#[test]
fn a_template_is_stored_read_listed_and_removed() {
    let r = rig();
    let put = call(&r, "PUT", "/_index_template/logs", Some(LOGS));
    assert_eq!(
        (put.status, text(&put)),
        (200, r#"{"acknowledged":true}"#.to_owned())
    );
    assert_eq!(call(&r, "HEAD", "/_index_template/logs", None).status, 200);
    assert_eq!(call(&r, "HEAD", "/_index_template/none", None).status, 404);
    let one = call(&r, "GET", "/_index_template/logs", None);
    assert_eq!(
        text(&one),
        format!(r#"{{"index_templates":[{{"name":"logs","index_template":{LOGS}}}]}}"#)
    );
    assert_eq!(
        call(&r, "POST", "/_index_template/metrics", Some(LOGS)).status,
        200
    );
    let all = text(&call(&r, "GET", "/_index_template", None));
    assert!(
        all.contains(r#""name":"logs""#) && all.contains(r#""name":"metrics""#),
        "{all}"
    );
    let prefix = text(&call(&r, "GET", "/_index_template/lo*", None));
    assert!(
        prefix.contains("logs") && !prefix.contains("metrics"),
        "{prefix}"
    );
    assert_eq!(
        call(&r, "DELETE", "/_index_template/logs", None).status,
        200
    );
    let gone = call(&r, "DELETE", "/_index_template/logs", None);
    assert_eq!(gone.status, 404);
    assert!(text(&gone).contains("template_missing"));
    assert_eq!(call(&r, "GET", "/_index_template/logs", None).status, 404);
}

#[test]
fn the_two_sets_are_separate() {
    let r = rig();
    assert_eq!(
        call(
            &r,
            "PUT",
            "/_component_template/base",
            Some(r#"{"template":{}}"#)
        )
        .status,
        200
    );
    assert_eq!(call(&r, "GET", "/_index_template/base", None).status, 404);
    let got = text(&call(&r, "GET", "/_component_template", None));
    assert_eq!(
        got,
        r#"{"component_templates":[{"name":"base","component_template":{"template":{}}}]}"#
    );
    let refused = call(&r, "PUT", "/_component_template/bad", Some(LOGS));
    assert_eq!(refused.status, 400);
}

#[test]
fn what_cannot_be_honoured_is_refused_and_stores_nothing() {
    let r = rig();
    assert_eq!(call(&r, "PUT", "/_index_template/x", None).status, 400);
    assert_eq!(
        call(&r, "PUT", "/_index_template/x", Some("[]")).status,
        400
    );
    assert_eq!(
        call(&r, "PUT", "/_index_template/_simulate", Some(LOGS)).status,
        501
    );
    assert_eq!(
        call(&r, "PUT", "/_index_template/a*", Some(LOGS)).status,
        501
    );
    let aliased =
        r#"{"index_patterns":["a"],"template":{"aliases":{"x":{"filter":{"term":{"a":1}}}}}}"#;
    assert_eq!(
        call(&r, "PUT", "/_index_template/x", Some(aliased)).status,
        501
    );
    assert_eq!(call(&r, "GET", "/_index_template/x", None).status, 404);
}

#[test]
fn create_true_refuses_a_name_that_exists() {
    let r = rig();
    assert_eq!(
        call(&r, "PUT", "/_index_template/logs", Some(LOGS)).status,
        200
    );
    let again = call(&r, "PUT", "/_index_template/logs?create=true", Some(LOGS));
    assert_eq!(again.status, 400);
    assert!(text(&again).contains("already exists"), "{}", text(&again));
    assert_eq!(
        call(&r, "PUT", "/_index_template/logs", Some(LOGS)).status,
        200
    );
}

#[test]
fn a_read_of_an_unchanged_set_is_one_get_and_nothing_is_listed() {
    let r = rig();
    assert_eq!(
        call(&r, "PUT", "/_index_template/logs", Some(LOGS)).status,
        200
    );
    assert_eq!(call(&r, "GET", "/_index_template", None).status, 200);
    let total = |r: &Rig| -> u64 { S3Op::ALL.iter().map(|op| r.store.meter().count(*op)).sum() };
    let before = total(&r);
    assert_eq!(call(&r, "GET", "/_index_template", None).status, 200);
    assert_eq!(total(&r) - before, 1, "one marker GET");
    assert_eq!(r.store.meter().count(S3Op::List), 0);
}

#[test]
fn stored_template_preview_composes_the_winner_and_lists_legacy_overlap() {
    let r = rig();
    let seed = |path, body| {
        let reply = call(&r, "PUT", path, Some(body));
        assert_eq!(reply.status, 200, "{path}: {}", text(&reply));
    };
    seed(
        "/_component_template/base",
        r#"{"template":{"settings":{"number_of_shards":1,"number_of_replicas":0}}}"#,
    );
    seed(
        "/_index_template/low",
        r#"{"index_patterns":["logs-*"],"priority":1,"template":{"settings":{"number_of_shards":3}}}"#,
    );
    seed(
        "/_template/old",
        r#"{"index_patterns":["logs-*old"],"order":1}"#,
    );
    let blobs: Arc<dyn BlobStore> = r.store.clone();
    let set = oss_meta::DocSet::new(blobs, "", oss_format::DocKind::IndexTemplate).expect("set");
    let body = br#"{"index_patterns":["logs-*"],"priority":2,"composed_of":"base","template":{"settings":{"number_of_shards":2}}}"#;
    set.put("winner", body, false, &mut vec![0; BUF])
        .expect("stored metadata");

    let index = "/_index_template/_simulate_index/logs-west";
    let first = call(&r, "POST", index, None);
    assert_eq!(first.status, 200, "{}", text(&first));
    let parsed: serde_json::Value = serde_json::from_slice(&first.body).expect("JSON");
    assert_eq!(
        parsed,
        serde_json::json!({
            "template": {
                "settings": {"index": {"number_of_shards": "2", "number_of_replicas": "0"}},
                "aliases": {}
            },
            "overlapping": [
                {"name":"low", "index_patterns":["logs-*"]},
                {"name":"old", "index_patterns":["logs-*old"]}
            ]
        })
    );

    let before: Vec<_> = S3Op::ALL
        .iter()
        .map(|op| r.store.meter().count(*op))
        .collect();
    let again = call(&r, "POST", index, None);
    assert_eq!(again.body, first.body);
    for (&op, previous) in S3Op::ALL.iter().zip(before) {
        assert_eq!(
            r.store.meter().count(op) - previous,
            if op == S3Op::Get { 2 } else { 0 }
        );
    }

    let named = call(&r, "POST", "/_index_template/_simulate/winner", None);
    assert_eq!(named.status, 200, "{}", text(&named));
    let named: serde_json::Value = serde_json::from_slice(&named.body).expect("JSON");
    assert_eq!(
        named["template"]["settings"],
        parsed["template"]["settings"]
    );
    assert_eq!(named["template"]["aliases"], serde_json::json!({}));
}

#[test]
fn stored_template_preview_matches_the_stock_empty_and_missing_responses() {
    let r = rig();
    let no_match = call(
        &r,
        "POST",
        "/_index_template/_simulate_index/unmatched",
        None,
    );
    assert_eq!((no_match.status, text(&no_match)), (200, "{}".to_owned()));
    let absent = call(&r, "POST", "/_index_template/_simulate/missing", None);
    assert_eq!(absent.status, 400, "{}", text(&absent));
    let body: serde_json::Value = serde_json::from_slice(&absent.body).expect("JSON");
    assert_eq!(
        body["error"]["reason"],
        "unable to simulate template [missing] that does not exist"
    );
}

#[test]
fn stored_template_preview_checks_timeouts_and_refuses_unsupported_input() {
    let r = rig();
    assert_eq!(
        call(&r, "PUT", "/_index_template/ordinary", Some(LOGS)).status,
        200
    );
    let path = "/_index_template/_simulate/ordinary";
    for query in ["?cluster_manager_timeout=1s", "?master_timeout=-1"] {
        let reply = call(&r, "POST", &format!("{path}{query}"), None);
        assert_eq!(reply.status, 200, "{}", text(&reply));
    }
    let both = call(
        &r,
        "POST",
        &format!("{path}?cluster_manager_timeout=1s&master_timeout=1s"),
        None,
    );
    assert_eq!(both.status, 400, "{}", text(&both));
    assert!(text(&both).contains("Please only use one of the request parameters"));
    let before = call(&r, "GET", "/_index_template", None);
    assert_eq!(before.status, 200);
    let inline = call(&r, "POST", path, Some(LOGS));
    assert_eq!(inline.status, 501, "{}", text(&inline));
    let inline_only = call(&r, "POST", "/_index_template/_simulate", Some(LOGS));
    assert_eq!(inline_only.status, 501, "{}", text(&inline_only));
    let missing = call(&r, "POST", "/_index_template/_simulate", None);
    assert_eq!(missing.status, 400, "{}", text(&missing));
    assert!(text(&missing).contains("either index name or index template body"));
    let after = call(&r, "GET", "/_index_template", None);
    assert_eq!(after.status, 200);
    assert_eq!(after.body, before.body);

    let stream = r#"{"index_patterns":["ds-*"],"data_stream":{}}"#;
    assert_eq!(
        call(&r, "PUT", "/_index_template/stream", Some(stream)).status,
        200
    );
    let preview = call(&r, "POST", "/_index_template/_simulate/stream", None);
    assert_eq!(preview.status, 501, "{}", text(&preview));
    assert!(text(&preview).contains("unsupported_template_preview"));

    let settings =
        r#"{"index_patterns":["docs-*"],"template":{"settings":{"index.blocks.write":"invalid"}}}"#;
    assert_eq!(
        call(&r, "PUT", "/_index_template/settings", Some(settings)).status,
        200
    );
    let preview = call(&r, "POST", "/_index_template/_simulate/settings", None);
    assert_eq!(preview.status, 501, "{}", text(&preview));
}

#[test]
fn stored_template_preview_validates_the_template_shape_and_dummy_shard_count() {
    let r = rig();
    let blobs: Arc<dyn BlobStore> = r.store.clone();
    let templates =
        oss_meta::DocSet::new(blobs, "", oss_format::DocKind::IndexTemplate).expect("set");
    let bad = br#"{"index_patterns":["bad-*"],"template":{"mappings":true}}"#;
    let partition = br#"{"index_patterns":["partition-*"],"template":{"settings":{"number_of_shards":4,"number_of_routing_shards":8,"routing_partition_size":2}}}"#;
    let mut buf = vec![0; BUF];
    templates.put("bad", bad, false, &mut buf).expect("stored");
    templates
        .put("partition", partition, false, &mut buf)
        .expect("stored");
    let unknown = call(&r, "POST", "/_index_template/_simulate_index/bad-one", None);
    assert_eq!(unknown.status, 501, "{}", unknown.text());
    let partition = call(
        &r,
        "POST",
        "/_index_template/_simulate_index/partition-one",
        None,
    );
    assert_eq!(partition.status, 400, "{}", partition.text());
    let body: serde_json::Value = serde_json::from_slice(&partition.body).expect("JSON");
    assert_eq!(
        body["error"]["reason"],
        "routing partition size [2] should be a positive number less than the number of shards [1] for [partition-one]"
    );
}

#[test]
fn stored_template_preview_skips_the_component_set_without_references() {
    let r = rig();
    let put = call(&r, "PUT", "/_index_template/logs", Some(LOGS));
    assert_eq!(put.status, 200, "{}", put.text());
    let get = |path, status| {
        let response = call(&r, "POST", path, None);
        assert_eq!(response.status, status, "{}", response.text());
    };
    get("/_index_template/_simulate/logs", 200);
    for (path, status) in [
        ("/_index_template/_simulate/missing", 400),
        ("/_index_template/_simulate_index/absent", 200),
        ("/_index_template/_simulate/logs", 200),
    ] {
        let before = r.store.meter().count(S3Op::Get);
        get(path, status);
        assert_eq!(r.store.meter().count(S3Op::Get) - before, 1);
    }
}

#[test]
fn stored_template_preview_prefers_unprefixed_settings_in_both_orders() {
    let r = rig();
    let blobs: Arc<dyn BlobStore> = r.store.clone();
    let templates =
        oss_meta::DocSet::new(blobs, "", oss_format::DocKind::IndexTemplate).expect("set");
    let mut scratch = vec![0; BUF];
    let first = br#"{"index_patterns":["west-*"],"template":{"settings":{"number_of_shards":2,"index.number_of_shards":3}}}"#;
    let last = br#"{"index_patterns":["east-*"],"template":{"settings":{"index.number_of_shards":3,"number_of_shards":2}}}"#;
    for (name, body) in [("west", first), ("east", last)] {
        templates
            .put(name, body, false, &mut scratch)
            .expect("stored");
        let got = call(
            &r,
            "POST",
            &format!("/_index_template/_simulate/{name}"),
            None,
        );
        assert_eq!(got.status, 200, "{}", got.text());
        let json: serde_json::Value = serde_json::from_slice(&got.body).expect("response");
        assert_eq!(
            json["template"]["settings"]["index"]["number_of_shards"],
            "2"
        );
    }
}

#[test]
fn stored_template_preview_enforces_stock_duration_minimums() {
    let r = rig();
    let blobs: Arc<dyn BlobStore> = r.store.clone();
    let templates =
        oss_meta::DocSet::new(blobs, "", oss_format::DocKind::IndexTemplate).expect("set");
    let mut scratch = vec![0; BUF];
    for (setting, minimum, good, error_kind) in [
        (
            "index.search.idle.after",
            "0m",
            "0ms",
            "invalid_index_template_exception",
        ),
        (
            "index.periodic_flush_interval",
            "-1",
            "0ms",
            "invalid_index_template_exception",
        ),
        (
            "index.refresh_interval",
            "-1",
            "-1ms",
            "illegal_argument_exception",
        ),
    ] {
        let body = |value| {
            serde_json::to_vec(&serde_json::json!({
                "index_patterns": ["logs-*"],
                "template": {"settings": {setting: value}},
            }))
            .expect("template")
        };
        templates
            .put("duration", &body(good), false, &mut scratch)
            .expect("stored");
        let path = "/_index_template/_simulate/duration";
        let accepted = call(&r, "POST", path, None);
        assert_eq!(accepted.status, 200, "{}", accepted.text());

        templates
            .put("duration", &body("-1s"), false, &mut scratch)
            .expect("stored");
        let refused = call(&r, "POST", path, None);
        assert_eq!(refused.status, 400, "{}", refused.text());
        let json: serde_json::Value = serde_json::from_slice(&refused.body).expect("response");
        assert_eq!(json["error"]["type"], error_kind);
        assert!(
            json["error"]["reason"]
                .as_str()
                .expect("reason")
                .contains(&format!(
                    "failed to parse value [-1s] for setting [{setting}], must be >= [{minimum}]"
                )),
            "{}",
            refused.text()
        );
    }
}

#[test]
fn stored_template_preview_refuses_excessive_member_checks_without_loading_components() {
    let r = rig();
    let blobs: Arc<dyn BlobStore> = r.store.clone();
    let templates =
        oss_meta::DocSet::new(blobs, "", oss_format::DocKind::IndexTemplate).expect("set");
    let mut meta = serde_json::Map::new();
    for id in 0..1600 {
        meta.insert(
            format!("long-legacy-metadata-key-{id:04}"),
            serde_json::Value::Null,
        );
    }
    let body = serde_json::json!({"index_patterns":["logs-*"],"composed_of":["rare"],"_meta":meta});
    let body = serde_json::to_vec(&body).expect("template");
    templates
        .put("busy", &body, false, &mut vec![0; BUF])
        .expect("stored");
    let path = "/_index_template/_simulate/busy";
    assert_eq!(call(&r, "POST", path, None).status, 429);
    let before = S3Op::ALL.map(|op| r.store.meter().count(op));
    let denied = call(&r, "POST", path, None);
    assert_eq!(denied.status, 429, "{}", denied.text());
    let json: serde_json::Value = serde_json::from_slice(&denied.body).expect("response");
    assert_eq!(json["error"]["type"], "circuit_breaking_exception");
    for (op, previous) in S3Op::ALL.into_iter().zip(before) {
        assert_eq!(
            r.store.meter().count(op) - previous,
            u64::from(op == S3Op::Get)
        );
    }
}
