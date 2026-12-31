//! docs/specs/mapping-root-meta: a booted node keeps a mapping's root `_meta`, as
//! Dashboards' saved-object migrations write it.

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

// AC-1, AC-2
#[test]
fn a_root_meta_is_created_echoed_updated_and_searches_still_work() {
    let dir = TempDir::new("boot-mapping-meta");
    let node = boot(dir.path());
    let mapping = r#"{"mappings":{"_meta":{"migrationMappingPropertyHashes":{"a":"h1"}},"properties":{"a":{"type":"keyword"}}}}"#;
    let made = call(&node, "PUT", "/m", Some(mapping));
    assert_eq!(made.status, 200, "{}", made.text());
    let got = |node: &Node| -> serde_json::Value {
        let r = call(node, "GET", "/m/_mapping", None);
        assert_eq!(r.status, 200, "{}", r.text());
        serde_json::from_str(&r.text()).expect("json")
    };
    assert_eq!(
        got(&node)["m"]["mappings"]["_meta"],
        serde_json::json!({"migrationMappingPropertyHashes": {"a": "h1"}})
    );
    let put = call(
        &node,
        "PUT",
        "/m/_mapping",
        Some(
            r#"{"_meta":{"migrationMappingPropertyHashes":{"a":"h2"}},"properties":{"b":{"type":"long"}}}"#,
        ),
    );
    assert_eq!(put.status, 200, "{}", put.text());
    let after = got(&node);
    assert_eq!(
        after["m"]["mappings"]["_meta"]["migrationMappingPropertyHashes"]["a"],
        "h2"
    );
    assert!(
        after["m"]["mappings"]["properties"]["b"].is_object(),
        "{after}"
    );
    // A put without `_meta` keeps it.
    let keep = call(
        &node,
        "PUT",
        "/m/_mapping",
        Some(r#"{"properties":{"c":{"type":"long"}}}"#),
    );
    assert_eq!(keep.status, 200, "{}", keep.text());
    assert!(got(&node)["m"]["mappings"]["_meta"].is_object());
    let wrote = call(
        &node,
        "PUT",
        "/m/_doc/1?refresh=true",
        Some(r#"{"a":"x","b":1}"#),
    );
    assert!(
        wrote.status == 200 || wrote.status == 201,
        "{}",
        wrote.text()
    );
    let found = call(
        &node,
        "POST",
        "/m/_search",
        Some(r#"{"query":{"term":{"a":"x"}}}"#),
    );
    assert!(found.text().contains("\"value\":1"), "{}", found.text());
}
