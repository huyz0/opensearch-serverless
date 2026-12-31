//! docs/specs/composite-agg: a `composite` over a date field, as a Vega or a
//! Dashboards table pages through days: its keys are the milliseconds.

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

fn written(node: &Node) {
    let mapping = r#"{"mappings":{"properties":{"at":{"type":"date"},"host":{"type":"keyword"}}}}"#;
    let made = call(node, "PUT", "/days", Some(mapping));
    assert_eq!(made.status, 200, "{}", made.text());
    let body = concat!(
        "{\"index\":{\"_id\":\"1\"}}\n{\"at\":\"2024-01-01T10:00:00Z\",\"host\":\"a\"}\n",
        "{\"index\":{\"_id\":\"2\"}}\n{\"at\":\"2024-01-01T12:00:00Z\",\"host\":\"b\"}\n",
        "{\"index\":{\"_id\":\"3\"}}\n{\"at\":\"2024-01-02T01:00:00Z\",\"host\":\"a\"}\n",
    );
    let r = call(node, "POST", "/days/_bulk?refresh=true", Some(body));
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(r.text().contains("\"errors\":false"), "{}", r.text());
}

fn composite(node: &Node, sources: &str) -> support::Reply {
    let body = format!(r#"{{"size":0,"aggs":{{"c":{{"composite":{{"sources":{sources}}}}}}}}}"#);
    call(node, "POST", "/days/_search", Some(&body))
}

// AC-12
#[test]
fn a_composite_over_a_date_field_keys_by_its_milliseconds() {
    let dir = TempDir::new("boot-composite-date");
    let node = boot(dir.path());
    written(&node);
    let r = composite(
        &node,
        r#"[{"d":{"date_histogram":{"field":"at","calendar_interval":"1d"}}},{"h":{"terms":{"field":"host"}}}]"#,
    );
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(
        r.text().contains(concat!(
            r#""c":{"after_key":{"d":1704153600000,"h":"a"},"buckets":["#,
            r#"{"key":{"d":1704067200000,"h":"a"},"doc_count":1},"#,
            r#"{"key":{"d":1704067200000,"h":"b"},"doc_count":1},"#,
            r#"{"key":{"d":1704153600000,"h":"a"},"doc_count":1}]}"#
        )),
        "{}",
        r.text()
    );
    let r = composite(&node, r#"[{"t":{"terms":{"field":"at","order":"desc"}}}]"#);
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(
        r.text()
            .contains(r#""buckets":[{"key":{"t":1704157200000},"doc_count":1},"#),
        "{}",
        r.text()
    );
    let r = composite(
        &node,
        r#"[{"x":{"histogram":{"field":"at","interval":1000}}}]"#,
    );
    assert_eq!(r.status, 400, "{}", r.text());
    assert!(
        r.text().contains(
            "a [histogram] source over the date field [at] is not supported by this node yet"
        ),
        "{}",
        r.text()
    );
}
