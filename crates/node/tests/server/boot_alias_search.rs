//! docs/specs/search-on-alias AC-8: a booted node searches an alias whose
//! name holds the registry's alias record, of one index and of several.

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

#[test]
fn a_booted_node_searches_an_alias_of_one_index_and_of_several() {
    let dir = TempDir::new("boot-alias-search");
    let node = boot(dir.path());
    for (index, id) in [("day-1", 1), ("day-2", 2)] {
        assert_eq!(call(&node, "PUT", &format!("/{index}"), None).status, 200);
        let put = call(
            &node,
            "PUT",
            &format!("/{index}/_doc/{id}?refresh=true"),
            Some(r#"{"n":1}"#),
        );
        assert_eq!(put.status, 201, "{}", put.text());
    }
    let alias = call(
        &node,
        "POST",
        "/_aliases",
        Some(
            r#"{"actions":[{"add":{"index":"day-1","alias":"one"}},{"add":{"index":"day-1","alias":"both"}},{"add":{"index":"day-2","alias":"both"}}]}"#,
        ),
    );
    assert_eq!(alias.status, 200, "{}", alias.text());
    for (name, hits) in [("one", 1), ("both", 2)] {
        let r = call(&node, "POST", &format!("/{name}/_search"), Some("{}"));
        assert_eq!(r.status, 200, "{name}: {}", r.text());
        let body: serde_json::Value = serde_json::from_str(&r.text()).expect("json");
        assert_eq!(body["hits"]["total"]["value"], hits, "{name}: {body}");
    }
}

#[test]
fn count_uses_the_resolved_single_index() {
    let dir = TempDir::new("boot-alias-count");
    let node = boot(dir.path());
    assert_eq!(call(&node, "PUT", "/docs", None).status, 200);
    let put = call(
        &node,
        "PUT",
        "/docs/_doc/1?refresh=true",
        Some(r#"{"n":1}"#),
    );
    assert_eq!(put.status, 201, "{}", put.text());
    assert_eq!(call(&node, "PUT", "/docs/_alias/one", None).status, 200);
    let concrete = call(&node, "GET", "/docs/_count?terminate_after=1", None);
    assert_eq!(concrete.status, 200, "{}", concrete.text());
    let expected: serde_json::Value = serde_json::from_str(&concrete.text()).expect("JSON");
    for path in [
        "/one/_count?terminate_after=1",
        "/docs,absent/_count?ignore_unavailable=true&terminate_after=1",
    ] {
        let response = call(&node, "GET", path, None);
        assert_eq!(response.status, 200, "{path}: {}", response.text());
        let body: serde_json::Value = serde_json::from_str(&response.text()).expect("JSON");
        assert_eq!(body["count"], 1, "{path}: {body}");
        assert!(body["terminated_early"].is_boolean(), "{path}: {body}");
        assert_eq!(body, expected, "{path}: {body}");
    }
}
