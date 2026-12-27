//! docs/specs/index-migration AC-1, AC-5 and AC-8 through a booted node's
//! routes: refusals that write nothing, a whole and a subset copy cut over
//! with the alias moved, and a run held for its signal, then cancelled.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use std::time::{Duration, Instant};

use crate::support;

use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;

fn boot(root: &std::path::Path) -> Node {
    let root = root.display().to_string();
    let config = NodeConfig::from_lookup(|key| {
        Some(
            match key {
                "OSS_NODE_ID" => "n1",
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => root.as_str(),
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => "127.0.0.1:0",
                _ => return None,
            }
            .to_owned(),
        )
    })
    .expect("valid");
    start(&config).expect("starts")
}

fn call(node: &Node, method: &str, target: &str, body: Option<&str>) -> support::Reply {
    support::request(node.addr(), method, target, body.map(str::as_bytes))
}

fn json(reply: &support::Reply) -> serde_json::Value {
    serde_json::from_str(&reply.text()).expect("json")
}

const MAPPING: &str = r#"{"settings":{"number_of_shards":3},"mappings":{"properties":{"tenant":{"type":"keyword"},"body":{"type":"text"}}}}"#;

/// `src` with 30 documents, tenant a on even numbers, behind alias `live`;
/// an empty `dst` with the same mapping.
fn indices(node: &Node) {
    for index in ["src", "dst"] {
        let r = call(node, "PUT", &format!("/{index}"), Some(MAPPING));
        assert_eq!(r.status, 200, "{index}: {}", r.text());
    }
    let mut bulk = String::new();
    for n in 0..30 {
        let tenant = if n % 2 == 0 { "a" } else { "b" };
        bulk.push_str(&format!(
            "{{\"index\":{{\"_index\":\"src\",\"_id\":\"d{n}\"}}}}\n{{\"tenant\":\"{tenant}\",\"body\":\"x\"}}\n"
        ));
    }
    let r = call(node, "POST", "/_bulk?refresh=true", Some(&bulk));
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(json(&r)["errors"], false, "{}", r.text());
    let r = call(node, "PUT", "/src/_alias/live", None);
    assert_eq!(r.status, 200, "{}", r.text());
}

/// The record of `id` once its phase is `phase`, within 60 s.
fn wait_for(node: &Node, id: &str, phase: &str) -> serde_json::Value {
    let started = Instant::now();
    loop {
        let r = call(node, "GET", &format!("/_serverless/migrations/{id}"), None);
        assert_eq!(r.status, 200, "{}", r.text());
        let record = json(&r);
        if record["phase"] == phase {
            return record;
        }
        assert!(
            !matches!(
                record["phase"].as_str(),
                Some("failed" | "cancelled" | "cut_over")
            ),
            "ended {record}, waiting for {phase}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "still {record}, waiting for {phase}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn count(node: &Node, index: &str, query: &str) -> u64 {
    assert_eq!(
        call(node, "POST", &format!("/{index}/_refresh"), None).status,
        200
    );
    let r = call(node, "POST", &format!("/{index}/_count"), Some(query));
    assert_eq!(r.status, 200, "{}", r.text());
    json(&r)["count"].as_u64().expect("count")
}

fn alias_members(node: &Node) -> Vec<String> {
    let r = call(node, "GET", "/_alias/live", None);
    assert_eq!(r.status, 200, "{}", r.text());
    let mut names: Vec<String> = json(&r)
        .as_object()
        .expect("object")
        .keys()
        .cloned()
        .collect();
    names.sort();
    names
}

#[test]
fn a_refused_start_names_its_reason_and_writes_nothing() {
    let dir = TempDir::new("migration-refusals");
    let node = boot(dir.path());
    indices(&node);
    for (body, reason) in [
        (
            r#"{"source":"nope","target":"dst"}"#,
            "no such index [nope]",
        ),
        (
            r#"{"source":"src","target":"gone"}"#,
            "no such index [gone]",
        ),
        (r#"{"source":"src","target":"src"}"#, "same index"),
        (
            r#"{"source":"src","target":"dst","mode":"move"}"#,
            "move is not supported",
        ),
        (
            r#"{"source":"src","target":"dst","query":{"match":{"tenant":"a"}}}"#,
            "match",
        ),
        (
            r#"{"source":"src","target":"dst","query":{"term":{"body":"x"}}}"#,
            "field [body] is text",
        ),
        (
            r#"{"source":"src","target":"dst","query":{"term":{"other":"x"}}}"#,
            "not mapped",
        ),
        (
            r#"{"source":"src","target":"dst","query":{"range":{"n":{"gte":"now-1d"}}}}"#,
            "now",
        ),
        (
            r#"{"source":"src","target":"dst","shards":2}"#,
            "unknown field [shards]",
        ),
    ] {
        let r = call(&node, "POST", "/_serverless/migrations/m1", Some(body));
        assert_eq!(r.status, 400, "{body}: {}", r.text());
        assert!(r.text().contains(reason), "{body}: {}", r.text());
        let read = call(&node, "GET", "/_serverless/migrations/m1", None);
        assert_eq!(read.status, 404, "{body} wrote a record: {}", read.text());
    }
    let r = call(&node, "POST", "/_serverless/migrations/a%2Fb", Some("{}"));
    assert_eq!(r.status, 400, "{}", r.text());
}

#[test]
fn a_whole_copy_cuts_over_and_moves_the_alias() {
    let dir = TempDir::new("migration-whole");
    let node = boot(dir.path());
    indices(&node);
    let body = r#"{"source":"src","target":"dst"}"#;
    let r = call(&node, "POST", "/_serverless/migrations/whole", Some(body));
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(json(&r), serde_json::json!({"accepted": true}));
    let again = call(&node, "POST", "/_serverless/migrations/whole", Some(body));
    assert_eq!(again.status, 409, "{}", again.text());
    let record = wait_for(&node, "whole", "cut_over");
    assert_eq!(record["copied"], 30, "{record}");
    assert_eq!(count(&node, "dst", "{}"), 30);
    assert_eq!(alias_members(&node), ["dst"]);
    let done = call(&node, "POST", "/_serverless/migrations/whole/_cancel", None);
    assert_eq!(done.status, 409, "{}", done.text());
    assert!(done.text().contains("already ended"), "{}", done.text());
}

#[test]
fn a_subset_copy_moves_only_the_documents_its_query_matches() {
    let dir = TempDir::new("migration-subset");
    let node = boot(dir.path());
    indices(&node);
    let body = r#"{"source":"src","target":"dst","query":{"term":{"tenant":"a"}}}"#;
    let r = call(&node, "POST", "/_serverless/migrations/sub", Some(body));
    assert_eq!(r.status, 200, "{}", r.text());
    wait_for(&node, "sub", "cut_over");
    assert_eq!(count(&node, "dst", "{}"), 15);
    let b = r#"{"query":{"term":{"tenant":"b"}}}"#;
    assert_eq!(count(&node, "dst", b), 0);
    assert_eq!(alias_members(&node), ["dst"]);
    // Guarded: a subset write through the source lands in the target.
    let w = call(
        &node,
        "PUT",
        "/src/_doc/late?refresh=true",
        Some(r#"{"tenant":"a"}"#),
    );
    assert_eq!(w.status, 201, "{}", w.text());
    assert_eq!(call(&node, "GET", "/dst/_doc/late", None).status, 200);
    assert_eq!(call(&node, "GET", "/src/_doc/late", None).status, 404);
}

#[test]
fn a_run_waits_for_its_signal_and_a_cancel_leaves_the_source_as_it_was() {
    let dir = TempDir::new("migration-signal");
    let node = boot(dir.path());
    indices(&node);
    let body = r#"{"source":"src","target":"dst","wait_for_signal":"go"}"#;
    let r = call(&node, "POST", "/_serverless/migrations/held", Some(body));
    assert_eq!(r.status, 200, "{}", r.text());
    wait_for(&node, "held", "catching_up");
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(
        alias_members(&node),
        ["src"],
        "no cutover before the signal"
    );
    let c = call(&node, "POST", "/_serverless/migrations/held/_cancel", None);
    assert_eq!(c.status, 200, "{}", c.text());
    wait_for(&node, "held", "cancelled");
    assert_eq!(alias_members(&node), ["src"]);
    let w = call(
        &node,
        "PUT",
        "/src/_doc/after?refresh=true",
        Some(r#"{"tenant":"a"}"#),
    );
    assert_eq!(w.status, 201, "{}", w.text());
    assert_eq!(
        call(&node, "GET", "/src/_doc/after", None).status,
        200,
        "no guard"
    );
    assert_eq!(count(&node, "src", "{}"), 31);

    let body = r#"{"source":"src","target":"dst","wait_for_signal":"go"}"#;
    let r = call(&node, "POST", "/_serverless/migrations/held2", Some(body));
    assert_eq!(r.status, 200, "{}", r.text());
    wait_for(&node, "held2", "catching_up");
    let s = call(
        &node,
        "POST",
        "/_serverless/migrations/held2/_signal/go",
        None,
    );
    assert_eq!(s.status, 200, "{}", s.text());
    wait_for(&node, "held2", "cut_over");
    assert_eq!(count(&node, "dst", "{}"), 31);
    assert_eq!(alias_members(&node), ["dst"]);
}
