//! docs/specs/highlight-query: a highlight takes a field's matches from its
//! `highlight_query` in place of the search's query, and reads `tags_schema`.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;
use serde_json::{Value, json};

use crate::support;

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

fn call(node: &Node, method: &str, target: &str, body: Option<&Value>) -> (u16, Value) {
    let bytes = body.map(|b| b.to_string().into_bytes());
    let r = support::request(node.addr(), method, target, bytes.as_deref());
    let text = r.text();
    (
        r.status,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    )
}

fn node_with_doc(dir: &TempDir) -> Node {
    let node = boot(dir.path());
    let (status, body) = call(
        &node,
        "PUT",
        "/h/_doc/1?refresh=true",
        Some(
            &json!({"txt": "the quick brown fox jumps over the lazy dog", "other": "a fox and a dog"}),
        ),
    );
    assert_eq!(status, 201, "{body}");
    node
}

fn marked(node: &Node, body: Value) -> Value {
    let (status, answer) = call(node, "POST", "/h/_search", Some(&body));
    assert_eq!(status, 200, "{answer}");
    answer["hits"]["hits"][0]["highlight"].clone()
}

// AC-1
#[test]
fn a_highlight_query_replaces_the_search_query_for_its_field() {
    let dir = TempDir::new("boot-highlight-query");
    let node = node_with_doc(&dir);
    let query = json!({"match": {"txt": "fox"}});
    // the search's own query marks the fox
    let own = marked(
        &node,
        json!({"query": query, "highlight": {"fields": {"txt": {}}}}),
    );
    assert_eq!(
        own["txt"][0],
        "the quick brown <em>fox</em> jumps over the lazy dog"
    );
    // a highlight_query on the highlight marks the dog instead
    let top = marked(
        &node,
        json!({"query": query, "highlight": {
            "highlight_query": {"match": {"txt": "dog"}}, "fields": {"txt": {}}}}),
    );
    assert_eq!(
        top["txt"][0],
        "the quick brown fox jumps over the lazy <em>dog</em>"
    );
    // a field's own highlight_query beats the highlight's, and a field without one keeps it
    let both = marked(
        &node,
        json!({"query": query, "highlight": {
            "require_field_match": false,
            "highlight_query": {"match": {"txt": "dog"}},
            "fields": {"txt": {"highlight_query": {"match": {"txt": "quick"}}}, "other": {}}}}),
    );
    assert_eq!(
        both["txt"][0],
        "the <em>quick</em> brown fox jumps over the lazy dog"
    );
    assert_eq!(both["other"][0], "a fox and a <em>dog</em>");
}

// AC-2
#[test]
fn a_bad_highlight_query_fails_the_search() {
    let dir = TempDir::new("boot-highlight-query-bad");
    let node = node_with_doc(&dir);
    let (status, body) = call(
        &node,
        "POST",
        "/h/_search",
        Some(&json!({"highlight": {"highlight_query": {"nope": {}}, "fields": {"txt": {}}}})),
    );
    assert_eq!(status, 400, "{body}");
    assert!(body.to_string().contains("highlight_query"), "{body}");
}

// AC-3
#[test]
fn the_styled_tags_schema_marks_with_the_first_styled_tag() {
    let dir = TempDir::new("boot-highlight-styled");
    let node = node_with_doc(&dir);
    let styled = marked(
        &node,
        json!({"query": {"match": {"txt": "fox"}},
               "highlight": {"tags_schema": "styled", "fields": {"txt": {}}, "force_source": true}}),
    );
    assert_eq!(
        styled["txt"][0],
        r#"the quick brown <em class="hlt1">fox</em> jumps over the lazy dog"#
    );
}

// AC-2
#[test]
fn a_top_hits_highlight_query_is_refused_and_a_field_one_names_its_wrapper() {
    let dir = TempDir::new("boot-highlight-query-top-hits");
    let node = node_with_doc(&dir);
    let (status, body) = call(
        &node,
        "POST",
        "/h/_search",
        Some(
            &json!({"size": 0, "aggs": {"t": {"top_hits": {"highlight": {
            "fields": {"txt": {"highlight_query": {"match": {"txt": "dog"}}}}}}}}}),
        ),
    );
    assert_eq!(status, 400, "{body}");
    assert!(body.to_string().contains("highlight_query"), "{body}");
    let (status, body) = call(
        &node,
        "POST",
        "/h/_search",
        Some(&json!({"highlight": {"fields": {"txt": {"highlight_query": {"nope": {}}}}}})),
    );
    assert_eq!(status, 400, "{body}");
    assert!(body.to_string().contains("highlight_query"), "{body}");
}
