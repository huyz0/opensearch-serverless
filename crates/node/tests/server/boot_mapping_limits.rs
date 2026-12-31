//! docs/specs/index-mapping-limits: an index's own mapping limits hold while
//! documents are written (the writer reads them when a shard opens and when a
//! mapping grows) and the reader serves what the writer admitted.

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

fn create(node: &Node, name: &str, settings: &str) {
    let body = format!(r#"{{"settings":{{{settings}}}}}"#);
    let made = call(node, "PUT", &format!("/{name}"), Some(&body));
    assert_eq!(made.status, 200, "{}", made.text());
}

fn index(node: &Node, name: &str, id: &str, doc: &str) -> support::Reply {
    let body = format!("{{\"index\":{{\"_id\":\"{id}\"}}}}\n{doc}\n");
    call(
        node,
        "POST",
        &format!("/{name}/_bulk?refresh=true"),
        Some(&body),
    )
}

fn wide(n: usize) -> String {
    let fields: Vec<String> = (0..n).map(|i| format!("\"f{i}\":{i}")).collect();
    format!("{{{}}}", fields.join(","))
}

// AC-1
#[test]
fn an_index_with_a_raised_total_fields_limit_takes_documents_the_default_refuses() {
    let dir = TempDir::new("boot-mapping-limits");
    let node = boot(dir.path());
    create(&node, "plain", "\"index.number_of_shards\":1");
    create(
        &node,
        "raised",
        "\"index.number_of_shards\":1,\"index.mapping.total_fields.limit\":1200",
    );
    let refused = index(&node, "plain", "1", &wide(1050));
    assert!(
        refused.text().contains("\"errors\":true"),
        "{}",
        refused.text()
    );
    assert!(
        refused
            .text()
            .contains("Limit of total fields [1000] has been exceeded"),
        "{}",
        refused.text()
    );
    let taken = index(&node, "raised", "1", &wide(1050));
    assert!(
        taken.text().contains("\"errors\":false"),
        "{}",
        taken.text()
    );
    let found = call(
        &node,
        "POST",
        "/raised/_search",
        Some(r#"{"query":{"range":{"f1049":{"gte":1049}}}}"#),
    );
    assert_eq!(found.status, 200, "{}", found.text());
    assert!(
        found.text().contains(r#""total":{"value":1"#),
        "{}",
        found.text()
    );
    let over = index(&node, "raised", "2", &wide(1300));
    assert!(
        over.text()
            .contains("Limit of total fields [1200] has been exceeded"),
        "{}",
        over.text()
    );
}

// AC-1
#[test]
fn a_depth_limit_applies_to_a_written_document() {
    let dir = TempDir::new("boot-mapping-depth");
    let node = boot(dir.path());
    create(
        &node,
        "shallow",
        "\"index.number_of_shards\":1,\"index.mapping.depth.limit\":3",
    );
    let ok = index(&node, "shallow", "1", r#"{"a":{"b":1}}"#);
    assert!(ok.text().contains("\"errors\":false"), "{}", ok.text());
    let deep = index(&node, "shallow", "2", r#"{"x":{"y":{"z":{"w":1}}}}"#);
    assert!(
        deep.text().contains("allowed limit of [3]"),
        "{}",
        deep.text()
    );
}

// AC-1b: documents that each add fields keep every field in the stored mapping.
#[test]
fn growth_over_many_documents_keeps_every_field_past_the_default_limit() {
    let dir = TempDir::new("boot-mapping-growth");
    let node = boot(dir.path());
    create(
        &node,
        "grow",
        "\"index.number_of_shards\":1,\"index.mapping.total_fields.limit\":3000",
    );
    let mut bulk = String::new();
    for d in 0..4 {
        let fields: Vec<String> = (0..400).map(|i| format!("\"d{d}f{i}\":{i}")).collect();
        bulk.push_str(&format!(
            "{{\"index\":{{\"_id\":\"{d}\"}}}}\n{{{}}}\n",
            fields.join(",")
        ));
    }
    let r = call(&node, "POST", "/grow/_bulk?refresh=true", Some(&bulk));
    assert!(r.text().contains("\"errors\":false"), "{}", r.text());
    let mapped = call(&node, "GET", "/grow/_mapping", None).text();
    for d in 0..4 {
        assert!(
            mapped.contains(&format!("\"d{d}f0\"")),
            "d{d}f0 missing from the mapping"
        );
        assert!(
            mapped.contains(&format!("\"d{d}f399\"")),
            "d{d}f399 missing"
        );
    }
    let found = call(
        &node,
        "POST",
        "/grow/_search",
        Some(r#"{"query":{"range":{"d0f399":{"gte":399}}}}"#),
    );
    assert!(
        found.text().contains(r#""total":{"value":1"#),
        "{}",
        found.text()
    );
}
