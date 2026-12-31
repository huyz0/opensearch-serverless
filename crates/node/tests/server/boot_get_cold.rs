//! docs/specs/node-doc-read-routes: a booted node answers a get, a multi-get
//! and an update of a shard it owns but has not opened since it started, as
//! after a restart, by opening the shard as a write does.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;
use serde_json::Value;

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

fn call(node: &Node, method: &str, target: &str, body: Option<&str>) -> (u16, Value) {
    let r = support::request(node.addr(), method, target, body.map(str::as_bytes));
    let text = r.text();
    (
        r.status,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    )
}

// AC-9
#[test]
fn a_read_after_a_restart_opens_the_shard_it_reads() {
    let dir = TempDir::new("boot-get-cold");
    {
        let node = boot(dir.path());
        let (status, body) = call(&node, "PUT", "/saved", None);
        assert_eq!(status, 200, "{body}");
        let (status, body) = call(
            &node,
            "PUT",
            "/saved/_doc/a?refresh=true",
            Some(r#"{"title":"one"}"#),
        );
        assert_eq!(status, 201, "{body}");
    }
    let node = boot(dir.path());
    let (status, got) = call(&node, "GET", "/saved/_doc/a", None);
    assert_eq!(status, 200, "{got}");
    assert_eq!(got["found"], true, "{got}");
    assert_eq!(got["_source"]["title"], "one", "{got}");
    let (status, docs) = call(&node, "POST", "/saved/_mget", Some(r#"{"ids":["a","b"]}"#));
    assert_eq!(status, 200, "{docs}");
    assert_eq!(docs["docs"][0]["found"], true, "{docs}");
    assert_eq!(docs["docs"][1]["found"], false, "{docs}");
}

// AC-9
#[test]
fn an_update_after_a_restart_reads_the_document_it_changes() {
    let dir = TempDir::new("boot-update-cold");
    {
        let node = boot(dir.path());
        let (status, body) = call(&node, "PUT", "/saved", None);
        assert_eq!(status, 200, "{body}");
        let (status, body) = call(
            &node,
            "PUT",
            "/saved/_doc/a?refresh=true",
            Some(r#"{"title":"one","n":1}"#),
        );
        assert_eq!(status, 201, "{body}");
    }
    let node = boot(dir.path());
    let (status, body) = call(
        &node,
        "POST",
        "/saved/_update/a?refresh=true",
        Some(r#"{"doc":{"title":"two"}}"#),
    );
    assert_eq!(status, 200, "{body}");
    let (_, got) = call(&node, "GET", "/saved/_doc/a", None);
    assert_eq!(got["_source"]["title"], "two", "{got}");
    assert_eq!(got["_source"]["n"], 1, "{got}");
}
