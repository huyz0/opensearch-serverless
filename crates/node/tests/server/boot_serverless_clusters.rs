//! docs/specs/serverless-clusters: the slot map and its companions are
//! cluster settings, checked alone and judged against what they replace.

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
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => "127.0.0.1:0",
                _ => return None,
            }
            .to_owned(),
        )
    })
    .expect("valid");
    start(&config).expect("starts")
}

fn put(node: &Node, settings: &str) -> (u16, String) {
    let body = format!(r#"{{"persistent":{{{settings}}}}}"#);
    let r = support::request(
        node.addr(),
        "PUT",
        "/_cluster/settings",
        Some(body.as_bytes()),
    );
    (r.status, r.text())
}

// AC-1, AC-2, AC-3, AC-6
#[test]
fn a_map_is_written_and_a_change_that_breaks_its_rules_is_refused() {
    let dir = TempDir::new("serverless-clusters");
    let node = boot(dir.path());
    let origins =
        r#""serverless.clusters.origins":"a=http://10.0.0.1:9200,b=http://10.0.0.2:9200""#;

    let shown = settings(&node);
    assert_eq!(
        shown["defaults"]["serverless.clusters.slots"], "",
        "{shown}"
    );
    assert_eq!(shown["defaults"]["serverless.clusters.self"], "", "{shown}");
    assert_eq!(
        shown["defaults"]["serverless.clusters.origins"], "",
        "{shown}"
    );

    // Checked alone: a map that misses slots.
    let (status, text) = put(&node, r#""serverless.clusters.slots":"1;_;0-99=a""#);
    assert_eq!(status, 400, "{text}");
    assert!(text.contains("serverless.clusters.slots"), "{text}");

    // Judged: a map with no self is refused.
    let map = r#""serverless.clusters.slots":"1;_;0-8000=a;8001-16383=b""#;
    let (status, text) = put(&node, &format!("{origins},{map}"));
    assert_eq!(status, 400, "{text}");

    let (status, text) = put(
        &node,
        &format!(r#"{origins},{map},"serverless.clusters.self":"a""#),
    );
    assert_eq!(status, 200, "{text}");

    // The epoch did not rise.
    let (status, text) = put(
        &node,
        r#""serverless.clusters.slots":"1;_;0-99=a>b;100-8000=a;8001-16383=b""#,
    );
    assert_eq!(status, 400, "{text}");
    assert!(text.contains("epoch"), "{text}");
    // Self is set once.
    let (status, text) = put(&node, r#""serverless.clusters.self":"b""#);
    assert_eq!(status, 400, "{text}");
    // A move that keeps the rules.
    let (status, text) = put(
        &node,
        r#""serverless.clusters.slots":"2;_;0-99=a>b;100-8000=a;8001-16383=b""#,
    );
    assert_eq!(status, 200, "{text}");

    let shown = settings(&node);
    assert_eq!(
        shown["persistent"]["serverless.clusters.slots"],
        "2;_;0-99=a>b;100-8000=a;8001-16383=b"
    );
    assert_eq!(shown["persistent"]["serverless.clusters.self"], "a");
}

fn settings(node: &Node) -> Value {
    let r = support::request(
        node.addr(),
        "GET",
        "/_cluster/settings?flat_settings=true&include_defaults=true",
        None,
    );
    serde_json::from_str(&r.text()).expect("json")
}
