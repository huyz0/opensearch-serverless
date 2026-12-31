//! docs/specs/constant-keyword: a booted node answers a constant keyword for every document.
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

// AC-4
#[test]
fn a_constant_keyword_matches_every_document_by_its_value() {
    let dir = TempDir::new("constant-keyword");
    let node = boot(dir.path());
    let made = call(
        &node,
        "PUT",
        "/logs",
        Some(
            r#"{"mappings":{"properties":{"k":{"type":"constant_keyword","value":"web"},"n":{"type":"keyword"}}}}"#,
        ),
    );
    assert_eq!(made.status, 200, "{}", made.text());
    for (id, body) in [("1", r#"{"n":"a"}"#), ("2", r#"{"n":"b","k":"web"}"#)] {
        let put = call(
            &node,
            "PUT",
            &format!("/logs/_doc/{id}?refresh=true"),
            Some(body),
        );
        assert_eq!(put.status, 201, "{}", put.text());
    }
    let wrong = call(&node, "PUT", "/logs/_doc/3", Some(r#"{"k":"db"}"#));
    assert_eq!(wrong.status, 400, "{}", wrong.text());
    for (query, total) in [
        (r#"{"term":{"k":"web"}}"#, 2),
        (r#"{"terms":{"k":["web","x"]}}"#, 2),
        (r#"{"prefix":{"k":"we"}}"#, 2),
        (r#"{"exists":{"field":"k"}}"#, 2),
        (r#"{"term":{"k":"db"}}"#, 0),
    ] {
        let found = call(
            &node,
            "POST",
            "/logs/_search",
            Some(&format!(r#"{{"query":{query}}}"#)),
        );
        assert_eq!(found.status, 200, "{query}: {}", found.text());
        assert!(
            found.text().contains(&format!(r#""value":{total}"#)),
            "{query}: {}",
            found.text()
        );
    }
    let caps = call(&node, "GET", "/logs/_field_caps?fields=k", None);
    assert!(caps.text().contains("constant_keyword"), "{}", caps.text());
}
