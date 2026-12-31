//! docs/specs/match-only-text: a booted node searches a `match_only_text` field as text.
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

// AC-3
#[test]
fn a_match_only_text_field_is_searched_as_text() {
    let dir = TempDir::new("match-only-text");
    let node = boot(dir.path());
    let made = call(
        &node,
        "PUT",
        "/logs",
        Some(r#"{"mappings":{"properties":{"msg":{"type":"match_only_text"}}}}"#),
    );
    assert_eq!(made.status, 200, "{}", made.text());
    for (id, msg) in [("1", "disk is full again"), ("2", "full disk now")] {
        let put = call(
            &node,
            "PUT",
            &format!("/logs/_doc/{id}?refresh=true"),
            Some(&format!(r#"{{"msg":"{msg}"}}"#)),
        );
        assert_eq!(put.status, 201, "{}", put.text());
    }
    let word = call(
        &node,
        "POST",
        "/logs/_search",
        Some(r#"{"query":{"match":{"msg":"disk"}}}"#),
    );
    assert_eq!(word.status, 200, "{}", word.text());
    assert!(word.text().contains(r#""value":2"#), "{}", word.text());
    let phrase = call(
        &node,
        "POST",
        "/logs/_search",
        Some(r#"{"query":{"match_phrase":{"msg":"is full"}}}"#),
    );
    assert_eq!(phrase.status, 200, "{}", phrase.text());
    assert!(phrase.text().contains(r#""value":1"#), "{}", phrase.text());
    let caps = call(&node, "GET", "/logs/_field_caps?fields=msg", None);
    assert_eq!(caps.status, 200, "{}", caps.text());
    assert!(caps.text().contains("match_only_text"), "{}", caps.text());
    let mapping = call(&node, "GET", "/logs/_mapping", None);
    assert!(
        mapping.text().contains("match_only_text"),
        "{}",
        mapping.text()
    );
}
