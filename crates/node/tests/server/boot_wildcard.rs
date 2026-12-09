//! docs/specs/wildcard-field: a `wildcard` field is refused until
//! `serverless.wildcard.enabled` is on, then indexes and searches by pattern
//! through the trigram doc-values format.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use std::time::{Duration, Instant};

use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;

use crate::support;

fn config(root: &std::path::Path) -> NodeConfig {
    let root = root.display().to_string();
    let lookup = |key: &str| {
        Some(
            match key {
                "OSS_NODE_ID" => "n1",
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => root.as_str(),
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => "127.0.0.1:0",
                "OSS_CLUSTER_SETTINGS_POLL_MS" => "50",
                _ => return None,
            }
            .to_owned(),
        )
    };
    NodeConfig::from_lookup(lookup).expect("valid")
}

fn call(node: &Node, method: &str, target: &str, body: Option<&str>) -> support::Reply {
    support::request(node.addr(), method, target, body.map(str::as_bytes))
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < Duration::from_secs(20), "{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

const MAPPING: &str =
    r#"{"mappings":{"properties":{"line":{"type":"wildcard"},"n":{"type":"integer"}}}}"#;

const LINES: [&str; 6] = [
    "GET /index.html 200",
    "GET /api/users/42 404",
    "POST /api/users 201",
    "get /Admin/Login 302",
    "ERROR connection reset by peer",
    "caf\u{e9} \u{1f600} done",
];

fn count(node: &Node, query: &str) -> u64 {
    let body = format!(r#"{{"query":{query},"size":0,"track_total_hits":true}}"#);
    let r = call(node, "POST", "/logs/_search", Some(&body));
    assert_eq!(r.status, 200, "{query}: {}", r.text());
    let v: serde_json::Value = serde_json::from_str(&r.text()).expect("json");
    v["hits"]["total"]["value"].as_u64().expect("total")
}

fn refused(node: &Node, method: &str, path: &str, body: &str) -> u16 {
    call(node, method, path, Some(body)).status
}

// docs/specs/wildcard-field AC-1, AC-2, AC-4
#[test]
fn a_wildcard_field_is_refused_until_the_setting_is_on_then_searches_by_pattern() {
    let dir = TempDir::new("wildcard-field");
    let node = start(&config(dir.path())).expect("starts");
    assert_eq!(
        call(&node, "PUT", "/logs", Some(MAPPING)).status,
        400,
        "off by default"
    );
    let r = call(
        &node,
        "PUT",
        "/_cluster/settings",
        Some(r#"{"persistent":{"serverless.wildcard.enabled":true}}"#),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    wait_for("the type is accepted", || {
        call(&node, "PUT", "/logs", Some(MAPPING)).status == 200
    });
    let mut bulk = String::new();
    for (i, line) in LINES.iter().enumerate() {
        bulk.push_str(&format!("{{\"index\":{{\"_id\":\"{i}\"}}}}\n"));
        bulk.push_str(&serde_json::json!({"line": line, "n": i}).to_string());
        bulk.push('\n');
    }
    let r = call(&node, "POST", "/logs/_bulk?refresh=true", Some(&bulk));
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(r.text().contains(r#""errors":false"#), "{}", r.text());
    let q = |kind: &str, value: &str| {
        format!(r#"{{"{kind}":{{"line":{}}}}}"#, serde_json::json!(value))
    };
    // Each case against a brute-force match of the same lines.
    assert_eq!(count(&node, &q("term", "POST /api/users 201")), 1);
    assert_eq!(count(&node, &q("term", "POST /api/users")), 0);
    assert_eq!(count(&node, &q("wildcard", "*/api/*")), 2);
    assert_eq!(count(&node, &q("wildcard", "*users*")), 2);
    assert_eq!(count(&node, &q("wildcard", "GET*")), 2);
    assert_eq!(count(&node, &q("wildcard", "??? /*")), 3);
    assert_eq!(count(&node, &q("wildcard", "*")), 6);
    assert_eq!(count(&node, &q("wildcard", "*\u{1f600}*")), 1);
    // `prefix` is `wildcard(value + "*")`, the value unescaped.
    assert_eq!(count(&node, &q("prefix", "GET /")), 2);
    assert_eq!(count(&node, &q("regexp", ".*(users|Login).*")), 3);
    assert_eq!(count(&node, &q("regexp", ".*")), 6);
    assert_eq!(
        count(
            &node,
            r#"{"wildcard":{"line":{"value":"*ADMIN*","case_insensitive":true}}}"#
        ),
        1
    );
    assert_eq!(count(&node, &q("wildcard", "*ADMIN*")), 0);
    assert_eq!(
        count(
            &node,
            r#"{"terms":{"line":["GET /index.html 200","ERROR connection reset by peer","nope"]}}"#
        ),
        2
    );
    assert_eq!(count(&node, r#"{"exists":{"field":"line"}}"#), 6);
    let r = call(&node, "GET", "/logs/_field_caps?fields=line", None);
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(
        r.text().contains(r#""wildcard":{"type":"wildcard","metadata_fields":false,"searchable":true,"aggregatable":false}"#)
            || (r.text().contains(r#""searchable":true"#) && r.text().contains(r#""aggregatable":false"#)),
        "{}",
        r.text()
    );
    // What stays refused is a 400 that names the field and the type.
    for (method, path, body) in [
        (
            "POST",
            "/logs/_search",
            r#"{"query":{"range":{"line":{"gte":"a"}}}}"#,
        ),
        (
            "POST",
            "/logs/_search",
            r#"{"query":{"fuzzy":{"line":"GET"}}}"#,
        ),
        ("POST", "/logs/_search", r#"{"sort":[{"line":"asc"}]}"#),
        (
            "POST",
            "/logs/_search",
            r#"{"aggs":{"a":{"terms":{"field":"line"}}}}"#,
        ),
        ("POST", "/logs/_search", r#"{"docvalue_fields":["line"]}"#),
        (
            "POST",
            "/logs/_search",
            r#"{"query":{"regexp":{"line":"(unclosed"}}}"#,
        ),
    ] {
        let r = call(&node, method, path, Some(body));
        assert_eq!(r.status, 400, "{body}: {}", r.text());
    }
    assert_eq!(
        refused(
            &node,
            "PUT",
            "/bad",
            r#"{"mappings":{"properties":{"l":{"type":"wildcard","doc_values":false}}}}"#
        ),
        400
    );
    assert_eq!(
        refused(
            &node,
            "PUT",
            "/bad2",
            r#"{"mappings":{"properties":{"l":{"type":"wildcard","normalizer":"lowercase"}}}}"#
        ),
        400
    );
    // Turned off again, the index that has the field keeps being served.
    let r = call(
        &node,
        "PUT",
        "/_cluster/settings",
        Some(r#"{"persistent":{"serverless.wildcard.enabled":false}}"#),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    wait_for("the type is refused for a new index", || {
        call(&node, "PUT", "/logs2", Some(MAPPING)).status == 400
    });
    assert_eq!(count(&node, &q("wildcard", "*/api/*")), 2);
}
