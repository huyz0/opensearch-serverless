//! docs/specs/date-format-reader: a booted node reads a range bound in a date field's
//! pattern format and refuses the parts that would print the field in another.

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

// AC-1, AC-2, AC-3
#[test]
fn a_pattern_date_field_is_ranged_in_its_format_and_refused_where_it_would_print() {
    let dir = TempDir::new("boot-date-format-reader");
    let node = boot(dir.path());
    let mapping = r#"{"mappings":{"properties":{"d":{"type":"date","format":"yyyy-MM-dd HH:mm:ss"},"day":{"type":"date","format":"dd/MM/yyyy||epoch_millis"}}}}"#;
    let made = call(&node, "PUT", "/p", Some(mapping));
    assert_eq!(made.status, 200, "{}", made.text());
    for (id, doc) in [
        (1, r#"{"d":"2024-01-02 03:04:05","day":"02/01/2024"}"#),
        (2, r#"{"d":"2024-01-03 00:00:00","day":"03/01/2024"}"#),
        (3, r#"{"d":"2024-02-01 12:00:00","day":1706745600000}"#),
    ] {
        let r = call(
            &node,
            "PUT",
            &format!("/p/_doc/{id}?refresh=true"),
            Some(doc),
        );
        assert!(r.status == 200 || r.status == 201, "{}", r.text());
    }
    let search = |body: &str| call(&node, "POST", "/p/_search", Some(body));
    let hits = |body: &str| -> String {
        let r = search(body);
        assert_eq!(r.status, 200, "{body}: {}", r.text());
        r.text()
    };
    assert!(
        hits(r#"{"query":{"range":{"d":{"gte":"2024-01-03 00:00:00"}}}}"#).contains(r#""value":2"#)
    );
    assert!(
        hits(
            r#"{"query":{"range":{"d":{"gt":"2024-01-02 03:04:05","lt":"2024-02-01 12:00:00"}}}}"#
        )
        .contains(r#""value":1"#)
    );
    assert!(hits(r#"{"query":{"range":{"day":{"gte":"03/01/2024"}}}}"#).contains(r#""value":2"#));
    // An epoch bound is read by the list's second format.
    assert!(hits(r#"{"query":{"range":{"day":{"gte":1706745600000}}}}"#).contains(r#""value":1"#));
    assert!(hits(r#"{"query":{"term":{"d":"2024-01-02 03:04:05"}}}"#).contains(r#""value":1"#));
    // A date alone is a day for `day`, and the round-up reads it to the end of the day.
    assert!(hits(r#"{"query":{"range":{"day":{"lte":"02/01/2024"}}}}"#).contains(r#""value":1"#));
    let bad = search(r#"{"query":{"range":{"d":{"gte":"2024-01-02"}}}}"#);
    assert_eq!(bad.status, 400, "{}", bad.text());
    assert!(
        bad.text()
            .contains("failed to parse date field [2024-01-02] with format [yyyy-MM-dd HH:mm:ss]"),
        "{}",
        bad.text()
    );
    let sorted = hits(r#"{"sort":[{"d":"desc"}],"_source":false}"#);
    assert!(
        sorted.find("\"_id\":\"3\"") < sorted.find("\"_id\":\"1\""),
        "{sorted}"
    );
    for body in [
        r#"{"aggs":{"h":{"date_histogram":{"field":"d","calendar_interval":"day"}}}}"#,
        r#"{"docvalue_fields":["d"]}"#,
        r#"{"fields":["day"]}"#,
    ] {
        let r = search(body);
        assert!(
            r.status == 400 || r.status == 501,
            "{body}: {} {}",
            r.status,
            r.text()
        );
        assert!(r.text().contains("format"), "{body}: {}", r.text());
    }
}
