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
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => crate::spare_addr(),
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

/// `_resume` of `id`, asked again while refused 409 for up to 10 s: a run
/// frees its indices as its thread ends, just after it records its end, so
/// a resume in between is refused.
fn resume_when_free(node: &Node, id: &str) -> support::Reply {
    let started = Instant::now();
    loop {
        let r = call(
            node,
            "POST",
            &format!("/_serverless/migrations/{id}/_resume"),
            None,
        );
        if r.status != 409 || started.elapsed() > Duration::from_secs(10) {
            return r;
        }
        std::thread::sleep(Duration::from_millis(50));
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
    // `capped` maps `tenant` with an `ignore_above` the source lacks;
    // `full` holds a document already.
    let capped = r#"{"mappings":{"properties":{"tenant":{"type":"keyword","ignore_above":4}}}}"#;
    assert_eq!(call(&node, "PUT", "/capped", Some(capped)).status, 200);
    assert_eq!(call(&node, "PUT", "/full", Some(MAPPING)).status, 200);
    let w = call(
        &node,
        "PUT",
        "/full/_doc/x?refresh=true",
        Some(r#"{"tenant":"a"}"#),
    );
    assert_eq!(w.status, 201, "{}", w.text());
    for (body, reason) in [
        (
            r#"{"source":"src","target":"capped","query":{"term":{"tenant":"a"}}}"#,
            "field [tenant] has ignore_above in the target",
        ),
        (
            r#"{"source":"src","target":"full"}"#,
            "target [full] is not empty, it holds 1 documents",
        ),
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

/// A query field the index and `_source` could read differently is
/// refused at the start, before anything is copied.
#[test]
fn a_query_field_the_count_could_read_differently_is_refused() {
    let dir = TempDir::new("migration-fields");
    let node = boot(dir.path());
    let mapping = |extra: &str| {
        format!(
            r#"{{"mappings":{{"properties":{{
                "title":{{"type":"keyword","fields":{{"raw":{{"type":"keyword"}}}}}},
                "nest":{{"type":"nested","properties":{{"t":{{"type":"keyword"}}}}}},
                "from":{{"type":"keyword","copy_to":"dest"}},
                "dest":{{"type":"keyword"}},
                "f":{{"type":"float"}},
                "d":{{"type":"date"}},
                "e":{{"type":"date","format":"epoch_second"}},
                "ni":{{"type":"keyword","index":false}},
                "nv":{{"type":"keyword","null_value":"z"}},
                "im":{{"type":"long","ignore_malformed":true}},
                "ia":{{"type":"keyword","ignore_above":3}}{extra}}}}}}}"#
        )
    };
    let made = call(
        &node,
        "PUT",
        "/odd",
        Some(&mapping(r#","k":{"type":"keyword"}"#)),
    );
    assert_eq!(made.status, 200, "{}", made.text());
    let made = call(
        &node,
        "PUT",
        "/odd2",
        Some(&mapping(
            r#","k":{"type":"long"},"only":{"type":"keyword"}"#,
        )),
    );
    assert_eq!(made.status, 200, "{}", made.text());
    for (query, reason) in [
        (r#"{"term":{"title.raw":"x"}}"#, "is a multi-field"),
        (r#"{"term":{"nest.t":"x"}}"#, "inside a nested object"),
        (r#"{"term":{"dest":"x"}}"#, "filled by copy_to"),
        (r#"{"term":{"f":1}}"#, "a float"),
        (r#"{"range":{"d":{"lte":"2024-01-31"}}}"#, "gte and lt only"),
        (
            r#"{"bool":{"filter":[{"term":{"d":"2024-01-31"}}]}}"#,
            "not a term",
        ),
        (r#"{"term":{"only":"x"}}"#, "is not mapped in the source"),
        (r#"{"term":{"ni":"x"}}"#, "is not indexed in the source"),
        (r#"{"term":{"nv":"x"}}"#, "has a null_value in the source"),
        (
            r#"{"term":{"im":1}}"#,
            "ignores malformed values in the source",
        ),
        (r#"{"term":{"ia":"x"}}"#, "has ignore_above in the source"),
        (
            r#"{"term":{"k":"x"}}"#,
            "mapped differently in the source and the target",
        ),
    ] {
        let body = format!(r#"{{"source":"odd","target":"odd2","query":{query}}}"#);
        let r = call(&node, "POST", "/_serverless/migrations/f1", Some(&body));
        assert_eq!(r.status, 400, "{query}: {}", r.text());
        assert!(r.text().contains(reason), "{query}: {}", r.text());
    }
    // A query this node cannot count on the source is refused too.
    let body = r#"{"source":"odd","target":"odd2","query":{"exists":{"field":"e"}}}"#;
    let r = call(&node, "POST", "/_serverless/migrations/f1", Some(body));
    assert_eq!(r.status, 400, "{}", r.text());
    assert!(
        r.text().contains("could not be counted on the source"),
        "{}",
        r.text()
    );
    // A date range by gte and lt is taken.
    let body = r#"{"source":"odd","target":"odd2","query":{"range":{"d":{"gte":"2024-01-01","lt":"2024-02-01"}}}}"#;
    let r = call(&node, "POST", "/_serverless/migrations/f2", Some(body));
    assert_eq!(r.status, 200, "{}", r.text());
    wait_for(&node, "f2", "cut_over");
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
    // A resume reads where the run ran and which run of the target's seal it was.
    assert_eq!(record["node"], "n1", "{record}");
    assert_eq!(record["seal_generation"], 1, "{record}");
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

    // The cancelled run left its copies in `dst`: a new run takes an empty
    // target.
    let body = r#"{"source":"src","target":"dst","wait_for_signal":"go"}"#;
    let r = call(&node, "POST", "/_serverless/migrations/held2", Some(body));
    assert_eq!(r.status, 400, "{}", r.text());
    assert!(
        r.text().contains("is not empty, it holds 30 documents"),
        "{}",
        r.text()
    );
    let r = call(&node, "PUT", "/dst2", Some(MAPPING));
    assert_eq!(r.status, 200, "{}", r.text());
    let body = r#"{"source":"src","target":"dst2","wait_for_signal":"go"}"#;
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
    let done = wait_for(&node, "held2", "cut_over");
    assert_eq!(count(&node, "dst2", "{}"), 31, "{done}");
    assert_eq!(alias_members(&node), ["dst2"]);
}

/// The members of alias `name`, and its write index.
fn alias_of(node: &Node, name: &str) -> (Vec<String>, Option<String>) {
    let r = call(node, "GET", &format!("/_alias/{name}"), None);
    assert_eq!(r.status, 200, "{}", r.text());
    let body = json(&r);
    let mut members: Vec<String> = body.as_object().expect("object").keys().cloned().collect();
    members.sort();
    let write = members
        .iter()
        .find(|m| body[m.as_str()]["aliases"][name]["is_write_index"] == true)
        .cloned();
    (members, write)
}

#[test]
fn the_cutover_moves_every_alias_and_its_write_index() {
    let dir = TempDir::new("migration-aliases");
    let node = boot(dir.path());
    indices(&node);
    assert_eq!(call(&node, "PUT", "/old", None).status, 200);
    let actions = r#"{"actions":[
        {"add":{"index":"old","alias":"both"}},
        {"add":{"index":"src","alias":"both","is_write_index":true}},
        {"add":{"index":"src","alias":"already"}},
        {"add":{"index":"dst","alias":"already"}}]}"#;
    let r = call(&node, "POST", "/_aliases", Some(actions));
    assert_eq!(r.status, 200, "{}", r.text());
    let body = r#"{"source":"src","target":"dst"}"#;
    let r = call(&node, "POST", "/_serverless/migrations/all", Some(body));
    assert_eq!(r.status, 200, "{}", r.text());
    let record = wait_for(&node, "all", "cut_over");
    assert!(record.get("reason").is_none(), "{record}");
    assert_eq!(alias_members(&node), ["dst"]);
    assert_eq!(
        alias_of(&node, "both"),
        (
            vec!["dst".to_owned(), "old".to_owned()],
            Some("dst".to_owned())
        )
    );
    assert_eq!(alias_of(&node, "already").0, ["dst"]);
}

#[test]
fn a_start_is_refused_past_the_running_limit_or_on_an_index_already_migrating() {
    let dir = TempDir::new("migration-limits");
    let node = boot(dir.path());
    indices(&node);
    for index in ["src2", "dst2"] {
        assert_eq!(call(&node, "PUT", &format!("/{index}"), None).status, 200);
    }
    let held = r#"{"source":"src","target":"dst","wait_for_signal":"go"}"#;
    let r = call(&node, "POST", "/_serverless/migrations/one", Some(held));
    assert_eq!(r.status, 200, "{}", r.text());
    // The same source, or its target as a source, under another id.
    for body in [
        r#"{"source":"src","target":"dst2"}"#,
        r#"{"source":"dst","target":"dst2"}"#,
    ] {
        let r = call(&node, "POST", "/_serverless/migrations/two", Some(body));
        // 409 while the first run is reserved, 400 once its shards are
        // counted as migrating: either refuses before writing.
        assert!(matches!(r.status, 400 | 409), "{body}: {}", r.text());
        assert!(r.text().contains("migrat"), "{body}: {}", r.text());
        let read = call(&node, "GET", "/_serverless/migrations/two", None);
        assert_eq!(read.status, 404, "{}", read.text());
    }
    let limit = r#"{"persistent":{"serverless.migration.max_running":1,"serverless.migration.max_queued":0}}"#;
    let r = call(&node, "PUT", "/_cluster/settings", Some(limit));
    assert_eq!(r.status, 200, "{}", r.text());
    let other = r#"{"source":"src2","target":"dst2"}"#;
    let r = call(&node, "POST", "/_serverless/migrations/three", Some(other));
    assert_eq!(r.status, 429, "{}", r.text());
    let wrong = call(
        &node,
        "POST",
        "/_serverless/migrations/one/_signal/stop",
        None,
    );
    assert_eq!(wrong.status, 400, "{}", wrong.text());
    let go = call(
        &node,
        "POST",
        "/_serverless/migrations/one/_signal/go",
        None,
    );
    assert_eq!(go.status, 200, "{}", go.text());
    wait_for(&node, "one", "cut_over");
    // The run frees its slot as its thread ends, just after it records the
    // cutover: a start in between is still past the limit.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let r = loop {
        let r = call(&node, "POST", "/_serverless/migrations/three", Some(other));
        if r.status != 429 || std::time::Instant::now() > deadline {
            break r;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    assert_eq!(r.status, 200, "{}", r.text());
    wait_for(&node, "three", "cut_over");
}

mod adopt;
mod anywhere;
mod listing;
mod queue;
mod queue_start;
mod resume;
mod retry;
mod seal;
