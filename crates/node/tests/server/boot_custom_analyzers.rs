//! docs/specs/custom-analyzers: a booted node builds the analyzers an index defines in
//! `index.analysis`, and indexes and searches with them.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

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
                "OSS_KNN" => "true",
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

const CREATE: &str = r#"{
  "settings": {"analysis": {
    "char_filter": {"amp": {"type": "mapping", "mappings": ["& => and"]}},
    "filter": {"no_the": {"type": "stop", "stopwords": ["the"]}},
    "analyzer": {"folding": {"type": "custom", "tokenizer": "whitespace",
        "char_filter": ["amp"], "filter": ["lowercase", "asciifolding", "no_the"]}}
  }},
  "mappings": {"properties": {"t": {"type": "text", "analyzer": "folding"}, "std": {"type": "text"}}}
}"#;

// AC-1, AC-2, AC-3
#[test]
fn a_defined_analyzer_indexes_and_matches_with_the_same_terms() {
    let dir = TempDir::new("boot-custom-analyzers");
    let node = boot(dir.path());
    let made = call(&node, "PUT", "/a", Some(CREATE));
    assert_eq!(made.status, 200, "{}", made.text());
    let doc = r#"{"t":"The Café & Bar","std":"The Café"}"#;
    let r = call(&node, "PUT", "/a/_doc/1?refresh=true", Some(doc));
    assert!(r.status == 200 || r.status == 201, "{}", r.text());
    let hits = |q: &str| {
        let r = call(
            &node,
            "POST",
            "/a/_search",
            Some(&format!(r#"{{"query":{q}}}"#)),
        );
        assert_eq!(r.status, 200, "{q}: {}", r.text());
        r.text().contains(r#""value":1"#)
    };
    assert!(hits(r#"{"match":{"t":"CAFE"}}"#));
    assert!(hits(r#"{"match":{"t":"and"}}"#));
    assert!(!hits(r#"{"match":{"t":"the"}}"#));
    assert!(hits(r#"{"match_phrase":{"t":"cafe and bar"}}"#));
    assert!(hits(r#"{"match":{"std":"café"}}"#));
    assert!(!hits(r#"{"match":{"std":"cafe"}}"#));
    // The stored descriptor keeps the stock keys, so the settings read back.
    let s = call(&node, "GET", "/a/_settings", None);
    assert!(s.text().contains("folding"), "{}", s.text());
}

// AC-4
#[test]
fn what_an_index_cannot_build_is_refused_at_create() {
    let dir = TempDir::new("boot-custom-analyzers-refused");
    let node = boot(dir.path());
    let bad = |settings: &str, mapping: &str| {
        let body = format!(r#"{{"settings":{{"analysis":{settings}}},"mappings":{mapping}}}"#);
        call(&node, "PUT", "/b", Some(&body))
    };
    let r = bad(
        r#"{"analyzer":{"a":{"tokenizer":"nope"}}}"#,
        r#"{"properties":{}}"#,
    );
    assert_eq!(r.status, 400, "{}", r.text());
    assert!(r.text().contains("nope"), "{}", r.text());
    let r = bad(
        r#"{"analyzer":{"a":{"tokenizer":"standard"}}}"#,
        r#"{"properties":{"t":{"type":"text","analyzer":"missing"}}}"#,
    );
    assert_eq!(r.status, 400, "{}", r.text());
    assert!(r.text().contains("has not been configured"), "{}", r.text());
    let r = bad(
        r#"{"analyzer":{"a":{"tokenizer":"standard"}}}"#,
        r#"{"properties":{"t":{"type":"text","analyzer":"a","search_analyzer":"standard"}}}"#,
    );
    assert_eq!(r.status, 400, "{}", r.text());
}

// AC-5
#[test]
fn analysis_settings_are_final_after_create() {
    let dir = TempDir::new("boot-custom-analyzers-final");
    let node = boot(dir.path());
    assert_eq!(call(&node, "PUT", "/a", Some(CREATE)).status, 200);
    let r = call(
        &node,
        "PUT",
        "/a/_settings",
        Some(r#"{"index.analysis.analyzer.folding.tokenizer":"standard"}"#),
    );
    assert_eq!(r.status, 400, "{}", r.text());
}
