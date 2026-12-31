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
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => crate::spare_addr(),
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
    // A regexp reads its operators under its `flags`: `@` is any string only with ANYSTRING.
    let flagged = |flags: &str| {
        count(
            &node,
            &format!(r#"{{"regexp":{{"line":{{"value":"GET@","flags":"{flags}"}}}}}}"#),
        )
    };
    assert_eq!(flagged("ALL"), 2);
    assert_eq!(flagged("ANYSTRING"), 2);
    assert_eq!(flagged("NONE"), 0);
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
        (
            "POST",
            "/logs/_search",
            r#"{"query":{"regexp":{"line":"(unclosed"}}}"#,
        ),
    ] {
        let r = call(&node, method, path, Some(body));
        assert_eq!(r.status, 400, "{body}: {}", r.text());
    }
    let r = call(
        &node,
        "POST",
        "/logs/_search",
        Some(r#"{"query":{"term":{"line":"POST /api/users 201"}},"docvalue_fields":["line"]}"#),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(
        r.text()
            .contains(r#""fields":{"line":["POST /api/users 201"]}"#),
        "{}",
        r.text()
    );
    // `doc_values: false` is read as stock reads it: searches are unchanged, `docvalue_fields` fails.
    let r = call(
        &node,
        "PUT",
        "/nodv",
        Some(r#"{"mappings":{"properties":{"l":{"type":"wildcard","doc_values":false}}}}"#),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    let r = call(
        &node,
        "PUT",
        "/nodv/_doc/1?refresh=true",
        Some(r#"{"l":"Hello World"}"#),
    );
    assert!(r.status < 300, "{}", r.text());
    let in_nodv = |body: &str| {
        let r = call(&node, "POST", "/nodv/_search", Some(body));
        (r.status, r.text())
    };
    let (status, text) = in_nodv(r#"{"query":{"wildcard":{"l":"*World"}},"size":0}"#);
    assert_eq!(status, 200, "{text}");
    assert!(text.contains(r#""value":1,"relation":"eq""#), "{text}");
    let (status, text) = in_nodv(r#"{"query":{"match_all":{}},"docvalue_fields":["l"]}"#);
    assert_eq!(status, 400, "{text}");
    assert!(text.contains("Can't load fielddata on [l]"), "{text}");
    // The built-in `lowercase` normalizer is served; any other is refused.
    let r = call(
        &node,
        "PUT",
        "/lc",
        Some(r#"{"mappings":{"properties":{"l":{"type":"wildcard","normalizer":"lowercase"}}}}"#),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    let r = call(
        &node,
        "PUT",
        "/lc/_doc/1?refresh=true",
        Some(r#"{"l":["Hello World","ZED"]}"#),
    );
    assert!(r.status < 300, "{}", r.text());
    for (query, hits) in [
        (r#"{"term":{"l":"HELLO WORLD"}}"#, 1),
        (r#"{"wildcard":{"l":"*WORLD"}}"#, 1),
        (r#"{"prefix":{"l":"ze"}}"#, 1),
        (r#"{"regexp":{"l":"[A-Z]+ .*"}}"#, 1),
        (r#"{"terms":{"l":["zed"]}}"#, 1),
        // `terms` is not normalised, as stock leaves it.
        (r#"{"terms":{"l":["ZED"]}}"#, 0),
    ] {
        let r = call(
            &node,
            "POST",
            "/lc/_search",
            Some(&format!(r#"{{"query":{query},"size":0}}"#)),
        );
        let want = format!(r#""value":{hits},"relation":"eq""#);
        assert!(r.text().contains(&want), "{query}: {}", r.text());
    }
    assert_eq!(
        refused(
            &node,
            "PUT",
            "/bad2",
            r#"{"mappings":{"properties":{"l":{"type":"wildcard","normalizer":"my_own"}}}}"#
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

// docs/specs/wildcard-field AC-9
#[test]
fn the_block_shift_is_validated_at_create_and_the_index_searches_at_a_small_block() {
    let dir = TempDir::new("wildcard-shift");
    let node = start(&config(dir.path())).expect("starts");
    let r = call(
        &node,
        "PUT",
        "/_cluster/settings",
        Some(r#"{"persistent":{"serverless.wildcard.enabled":true}}"#),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    let create = |shift: &str| {
        let body = format!(
            r#"{{"settings":{{"index.number_of_shards":1,"index.serverless.wildcard.block_shift":{shift}}},"mappings":{{"properties":{{"line":{{"type":"wildcard"}}}}}}}}"#
        );
        call(&node, "PUT", "/logs", Some(&body)).status
    };
    wait_for("the type is accepted", || create("2") != 400);
    assert_eq!(create("2"), 400, "the index exists now");
    let dir2 = TempDir::new("wildcard-shift-bad");
    let other = start(&config(dir2.path())).expect("starts");
    let r = call(
        &other,
        "PUT",
        "/_cluster/settings",
        Some(r#"{"persistent":{"serverless.wildcard.enabled":true}}"#),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    for bad in ["11", "-1", "\"x\""] {
        let body = format!(
            r#"{{"settings":{{"index.serverless.wildcard.block_shift":{bad}}},"mappings":{{"properties":{{"line":{{"type":"wildcard"}}}}}}}}"#
        );
        wait_for("the setting is read", || {
            call(&other, "PUT", "/logs", Some(&body)).status != 200
        });
        assert_eq!(
            call(&other, "PUT", "/logs", Some(&body)).status,
            400,
            "{bad}"
        );
    }
    let mut bulk = String::new();
    for i in 0..40 {
        bulk.push_str(&format!("{{\"index\":{{\"_id\":\"{i}\"}}}}\n"));
        bulk.push_str(&format!("{{\"line\":\"GET /api/item/{i} 200\"}}\n"));
    }
    let r = call(&node, "POST", "/logs/_bulk?refresh=true", Some(&bulk));
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(count(&node, r#"{"wildcard":{"line":"*item/3*"}}"#), 11);
    assert_eq!(count(&node, r#"{"wildcard":{"line":"*/item/7 *"}}"#), 1);
}

// docs/specs/wildcard-field AC-4: a document holds several values, each matched alone.
#[test]
fn a_document_with_several_values_matches_on_each_one_and_never_across_two() {
    let dir = TempDir::new("wildcard-array");
    let node = start(&config(dir.path())).expect("starts");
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
    let bulk = concat!(
        "{\"index\":{\"_id\":\"0\"}}\n{\"n\":0,\"line\":[\"beta two\",\"alpha one\",\"beta two\"]}\n",
        "{\"index\":{\"_id\":\"1\"}}\n{\"n\":1,\"line\":\"alpha\"}\n",
        "{\"index\":{\"_id\":\"2\"}}\n{\"n\":2,\"line\":[\"gamma\",null,\"\"]}\n",
    );
    let r = call(&node, "POST", "/logs/_bulk?refresh=true", Some(bulk));
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(r.text().contains(r#""errors":false"#), "{}", r.text());
    let q = |kind: &str, value: &str| {
        format!(r#"{{"{kind}":{{"line":{}}}}}"#, serde_json::json!(value))
    };
    assert_eq!(count(&node, &q("term", "alpha one")), 1);
    assert_eq!(count(&node, &q("term", "alpha")), 1, "only doc 1");
    assert_eq!(
        count(&node, &q("term", "beta two")),
        1,
        "a repeat is one value"
    );
    assert_eq!(count(&node, &q("wildcard", "*one")), 1);
    assert_eq!(count(&node, &q("wildcard", "beta*")), 1);
    assert_eq!(
        count(&node, &q("wildcard", "*one*beta*")),
        0,
        "no match across two values"
    );
    assert_eq!(count(&node, &q("prefix", "alpha")), 2);
    assert_eq!(count(&node, &q("regexp", ".*(gamma|two).*")), 2);
    assert_eq!(count(&node, &q("term", "")), 0);
    assert_eq!(count(&node, r#"{"exists":{"field":"line"}}"#), 3);
    let r = call(
        &node,
        "POST",
        "/logs/_search",
        Some(
            r#"{"query":{"ids":{"values":["0","2"]}},"docvalue_fields":["line"],"sort":[{"n":"asc"}]}"#,
        ),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(
        r.text()
            .contains(r#""fields":{"line":["alpha one","beta two"]}"#),
        "sorted, without the repeat: {}",
        r.text()
    );
    assert!(
        r.text().contains(r#""fields":{"line":["","gamma"]}"#),
        "{}",
        r.text()
    );
    // The values of a document together stay under the largest term.
    let big = "x".repeat(20_000);
    let body = serde_json::json!({"n": 9, "line": [big, "y".repeat(20_000)]}).to_string();
    let r = call(&node, "PUT", "/logs/_doc/9", Some(&body));
    assert_eq!(r.status, 400, "{}", r.text());
    assert!(r.text().contains("immense term"), "{}", r.text());
    let body = serde_json::json!({"n": 9, "line": [big]}).to_string();
    assert_eq!(call(&node, "PUT", "/logs/_doc/9", Some(&body)).status, 201);
}

/// Not a check: writes a store with a wildcard index and a keyword index for the Java shell's own
/// open to read (docs/adr/0204). `OSS_XSTORE=<dir> cargo test ... write_a_store_for_the_java_shell -- --ignored`.
#[test]
#[ignore = "writes a store for the Java shell; needs OSS_XSTORE"]
fn write_a_store_for_the_java_shell() {
    let root = std::path::PathBuf::from(std::env::var("OSS_XSTORE").expect("OSS_XSTORE"));
    std::fs::create_dir_all(&root).expect("dir");
    let node = start(&config(&root)).expect("starts");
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
    let plain = r#"{"mappings":{"properties":{"line":{"type":"keyword"},"n":{"type":"integer"}}}}"#;
    assert_eq!(call(&node, "PUT", "/plain", Some(plain)).status, 200);
    for index in ["logs", "plain"] {
        let mut bulk = String::new();
        for (i, line) in LINES.iter().enumerate() {
            bulk.push_str(&format!("{{\"index\":{{\"_id\":\"{i}\"}}}}\n"));
            bulk.push_str(&serde_json::json!({"line": line, "n": i}).to_string());
            bulk.push('\n');
        }
        let r = call(
            &node,
            "POST",
            &format!("/{index}/_bulk?refresh=true"),
            Some(&bulk),
        );
        assert_eq!(r.status, 200, "{}", r.text());
        let r = call(&node, "POST", &format!("/{index}/_flush?force=true"), None);
        println!("flush {index}: {} {}", r.status, r.text());
    }
    std::thread::sleep(Duration::from_secs(3));
}
