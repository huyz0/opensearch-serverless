//! docs/specs/field-alias: a booted node searches and sorts through a field alias and
//! refuses the parts it does not resolve.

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

// AC-1, AC-2, AC-3, AC-4
#[test]
fn an_alias_is_searched_sorted_and_reported_and_other_parts_refuse_it() {
    let dir = TempDir::new("boot-field-alias");
    let node = boot(dir.path());
    let mapping = r#"{"mappings":{"properties":{"host":{"properties":{"name":{"type":"keyword"}}},"hostname":{"type":"alias","path":"host.name"},"n":{"type":"long"},"num":{"type":"alias","path":"n"},"t":{"type":"text"},"txt":{"type":"alias","path":"t"}}}}"#;
    let made = call(&node, "PUT", "/a", Some(mapping));
    assert_eq!(made.status, 200, "{}", made.text());
    let echoed = call(&node, "GET", "/a/_mapping", None).text();
    assert!(
        echoed.contains(r#""hostname":{"type":"alias","path":"host.name"}"#),
        "{echoed}"
    );
    for (id, doc) in [
        (1, r#"{"host":{"name":"web"},"n":3,"t":"red fox"}"#),
        (2, r#"{"host":{"name":"db"},"n":1,"t":"blue fox"}"#),
        (3, r#"{"host":{"name":"web"},"n":2,"t":"green"}"#),
    ] {
        let r = call(
            &node,
            "PUT",
            &format!("/a/_doc/{id}?refresh=true"),
            Some(doc),
        );
        assert!(r.status == 200 || r.status == 201, "{}", r.text());
    }
    let search = |body: &str| call(&node, "POST", "/a/_search", Some(body));
    let total = |body: &str| -> String {
        let r = search(body);
        assert_eq!(r.status, 200, "{body}: {}", r.text());
        r.text()
    };
    assert!(total(r#"{"query":{"term":{"hostname":"web"}}}"#).contains(r#""value":2"#));
    assert!(total(r#"{"query":{"terms":{"hostname":["db","web"]}}}"#).contains(r#""value":3"#));
    assert!(total(r#"{"query":{"range":{"num":{"gte":2}}}}"#).contains(r#""value":2"#));
    assert!(total(r#"{"query":{"match":{"txt":"fox"}}}"#).contains(r#""value":2"#));
    assert!(
        total(r#"{"query":{"bool":{"filter":[{"exists":{"field":"hostname"}},{"term":{"hostname":"db"}}]}}}"#)
            .contains(r#""value":1"#)
    );
    let sorted = total(r#"{"sort":[{"num":"asc"}],"_source":false}"#);
    let ids: Vec<&str> = sorted
        .match_indices("\"_id\":\"")
        .map(|(i, _)| &sorted[i + 7..i + 8])
        .collect();
    assert_eq!(ids, ["2", "3", "1"], "{sorted}");
    // A write to an alias, and the parts that are not resolved, are refused.
    let write = call(&node, "PUT", "/a/_doc/9", Some(r#"{"hostname":"x"}"#));
    assert_eq!(write.status, 400, "{}", write.text());
    assert!(
        write
            .text()
            .contains("Cannot write to a field alias [hostname]"),
        "{}",
        write.text()
    );
    for body in [
        r#"{"aggs":{"h":{"terms":{"field":"hostname"}}}}"#,
        r#"{"docvalue_fields":["hostname"]}"#,
        r#"{"highlight":{"fields":{"txt":{}}}}"#,
        r#"{"collapse":{"field":"hostname"}}"#,
        r#"{"query":{"query_string":{"query":"fox","default_field":"txt"}}}"#,
    ] {
        let r = search(body);
        assert_eq!(r.status, 400, "{body}: {}", r.text());
        assert!(r.text().contains("field alias"), "{body}: {}", r.text());
    }
    // The target's own name still works in those parts.
    assert!(total(r#"{"aggs":{"h":{"terms":{"field":"host.name"}}}}"#).contains("web"));
    let caps = call(&node, "GET", "/a/_field_caps?fields=hostname,num", None);
    assert_eq!(caps.status, 200, "{}", caps.text());
    assert!(
        caps.text().contains(r#""keyword""#) && caps.text().contains(r#""long""#),
        "{}",
        caps.text()
    );
}
