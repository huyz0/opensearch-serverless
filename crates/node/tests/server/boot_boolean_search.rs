//! docs/specs/boolean-field: a booted node writes a `boolean` field and serves
//! its term, terms, match, range and exists queries, its `fields` and
//! `docvalue_fields`, and refuses what it does not serve yet.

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

/// Document `n`'s flag as its source writes it; the fifth has none.
const DOCS: [(u32, Option<&str>); 5] = [
    (1, Some("true")),
    (2, Some("false")),
    (3, Some("\"true\"")),
    (4, Some("\"\"")),
    (5, None),
];

fn written(node: &Node) {
    let mapping = r#"{"mappings":{"properties":{"on":{"type":"boolean"},"n":{"type":"integer"}}}}"#;
    let made = call(node, "PUT", "/flags", Some(mapping));
    assert_eq!(made.status, 200, "{}", made.text());
    let mut body = String::new();
    for (n, on) in DOCS {
        body.push_str(&format!("{{\"index\":{{\"_id\":\"{n}\"}}}}\n"));
        match on {
            Some(on) => body.push_str(&format!("{{\"n\":{n},\"on\":{on}}}\n")),
            None => body.push_str(&format!("{{\"n\":{n}}}\n")),
        }
    }
    let r = call(node, "POST", "/flags/_bulk?refresh=true", Some(&body));
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(r.text().contains("\"errors\":false"), "{}", r.text());
}

fn search(node: &Node, body: &str) -> support::Reply {
    call(node, "POST", "/flags/_search", Some(body))
}

/// The ids `query` matches, in `n` order.
fn ids(node: &Node, query: &str) -> Vec<u32> {
    let body = format!(r#"{{"size":10,"_source":false,"sort":["n"],"query":{query}}}"#);
    let r = search(node, &body);
    assert_eq!(r.status, 200, "{query}: {}", r.text());
    r.text()
        .split("\"_id\":\"")
        .skip(1)
        .filter_map(|s| s.split('"').next()?.parse().ok())
        .collect()
}

// AC-1
#[test]
fn a_boolean_field_is_searched_by_value_set_and_range() {
    let dir = TempDir::new("boot-boolean-search");
    let node = boot(dir.path());
    written(&node);
    for (query, want) in [
        (r#"{"term":{"on":true}}"#, vec![1, 3]),
        (r#"{"term":{"on":"false"}}"#, vec![2, 4]),
        (r#"{"match":{"on":"true"}}"#, vec![1, 3]),
        (r#"{"terms":{"on":[false]}}"#, vec![2, 4]),
        (r#"{"terms":{"on":[true,"false"]}}"#, vec![1, 2, 3, 4]),
        (r#"{"range":{"on":{"gt":false}}}"#, vec![1, 3]),
        (r#"{"range":{"on":{"lt":true}}}"#, vec![2, 4]),
        (
            r#"{"range":{"on":{"gte":false,"lte":true}}}"#,
            vec![1, 2, 3, 4],
        ),
        (r#"{"exists":{"field":"on"}}"#, vec![1, 2, 3, 4]),
        (
            r#"{"bool":{"filter":[{"match_phrase":{"on":"true"}}],"must_not":[{"term":{"n":1}}]}}"#,
            vec![3],
        ),
    ] {
        assert_eq!(ids(&node, query), want, "{query}");
    }
    let r = search(&node, r#"{"query":{"term":{"on":"yes"}}}"#);
    assert_eq!(r.status, 400, "{}", r.text());
    assert!(
        r.text()
            .contains("Can't parse boolean value [yes], expected [true] or [false]"),
        "{}",
        r.text()
    );
}

// AC-2
#[test]
fn a_boolean_field_is_fetched_as_true_or_false() {
    let dir = TempDir::new("boot-boolean-fetch");
    let node = boot(dir.path());
    written(&node);
    let r = search(
        &node,
        r#"{"size":10,"_source":false,"sort":["n"],"docvalue_fields":["on"]}"#,
    );
    assert_eq!(r.status, 200, "{}", r.text());
    let text = r.text();
    for (n, want) in [(1, "true"), (2, "false"), (3, "true"), (4, "false")] {
        assert!(
            text.contains(&format!(
                r#""_id":"{n}","_score":null,"fields":{{"on":[{want}]}}"#
            )),
            "{n}: {text}"
        );
    }
    let r = search(
        &node,
        r#"{"size":10,"_source":false,"sort":["n"],"fields":["on"]}"#,
    );
    assert_eq!(r.status, 200, "{}", r.text());
    let text = r.text();
    for (n, want) in [(1, "true"), (2, "false"), (3, "true"), (4, "false")] {
        assert!(
            text.contains(&format!(
                r#""_id":"{n}","_score":null,"fields":{{"on":[{want}]}}"#
            )),
            "{n}: {text}"
        );
    }
    for (body, reason) in [
        (
            r#"{"docvalue_fields":[{"field":"on","format":"x"}]}"#,
            "Field [on] of type [boolean] does not support custom formats",
        ),
        (
            r#"{"fields":[{"field":"on","format":"x"}]}"#,
            "Field [on] of type [boolean] doesn't support formats.",
        ),
    ] {
        let r = search(&node, body);
        assert_eq!(r.status, 400, "{body}: {}", r.text());
        assert!(r.text().contains(reason), "{body}: {}", r.text());
    }
}

// AC-4
#[test]
fn a_boolean_field_sorts_as_zero_and_one() {
    let dir = TempDir::new("boot-boolean-sort");
    let node = boot(dir.path());
    written(&node);
    let r = search(
        &node,
        r#"{"size":10,"_source":false,"sort":[{"on":"asc"},"n"]}"#,
    );
    assert_eq!(r.status, 200, "{}", r.text());
    let text = r.text();
    let order: Vec<&str> = text
        .split("\"_id\":\"")
        .skip(1)
        .filter_map(|s| s.split('"').next())
        .collect();
    assert_eq!(order, ["2", "4", "1", "3", "5"], "{text}");
    assert!(text.contains(r#""sort":[0,2]"#), "{text}");
    assert!(text.contains(r#""sort":[1,1]"#), "{text}");
    let r = search(
        &node,
        r#"{"size":1,"_source":false,"sort":[{"on":"desc"},"n"]}"#,
    );
    assert!(r.text().contains(r#""_id":"1""#), "{}", r.text());
}

// AC-5
#[test]
fn a_boolean_field_aggregates_with_its_values_as_true_or_false() {
    let dir = TempDir::new("boot-boolean-aggs");
    let node = boot(dir.path());
    written(&node);
    let r = search(
        &node,
        r#"{"size":0,"aggs":{"t":{"terms":{"field":"on"}},"lo":{"min":{"field":"on"}},"hi":{"max":{"field":"on"}},"s":{"sum":{"field":"on"}},"a":{"avg":{"field":"on"}},"st":{"stats":{"field":"on"}},"c":{"value_count":{"field":"on"}},"u":{"cardinality":{"field":"on"}}}}"#,
    );
    assert_eq!(r.status, 200, "{}", r.text());
    let text = r.text();
    for want in [
        r#""t":{"doc_count_error_upper_bound":0,"sum_other_doc_count":0,"buckets":[{"key":0,"key_as_string":"false","doc_count":2},{"key":1,"key_as_string":"true","doc_count":2}]}"#,
        r#""lo":{"value":0.0,"value_as_string":"false"}"#,
        r#""hi":{"value":1.0,"value_as_string":"true"}"#,
        r#""s":{"value":2.0,"value_as_string":"true"}"#,
        r#""a":{"value":0.5,"value_as_string":"true"}"#,
        r#""st":{"count":4,"min":0.0,"max":1.0,"avg":0.5,"sum":2.0,"min_as_string":"false","max_as_string":"true","avg_as_string":"true","sum_as_string":"true"}"#,
        r#""c":{"value":4}"#,
        r#""u":{"value":2}"#,
    ] {
        assert!(text.contains(want), "{want}: {text}");
    }
    let r = search(
        &node,
        r#"{"size":0,"aggs":{"h":{"histogram":{"field":"on","interval":1}},"k":{"histogram":{"field":"on","interval":1,"keyed":true}}}}"#,
    );
    assert_eq!(r.status, 200, "{}", r.text());
    let text = r.text();
    for want in [
        r#""h":{"buckets":[{"key_as_string":"false","key":0.0,"doc_count":2},{"key_as_string":"true","key":1.0,"doc_count":2}]}"#,
        r#""k":{"buckets":{"false":{"key_as_string":"false","key":0.0,"doc_count":2},"true":{"key_as_string":"true","key":1.0,"doc_count":2}}}"#,
    ] {
        assert!(text.contains(want), "{want}: {text}");
    }
    for (body, reason) in [
        (
            r#"{"aggs":{"r":{"range":{"field":"on","ranges":[{"to":1}]}}}}"#,
            "aggregating a [boolean] field [on] is not supported by this node yet",
        ),
        (
            r#"{"aggs":{"m":{"max":{"field":"on","missing":"true"}}}}"#,
            "the [missing] of a [max] aggregation over a boolean field is not supported by this node yet",
        ),
    ] {
        let r = search(&node, body);
        assert_eq!(r.status, 400, "{body}: {}", r.text());
        assert!(r.text().contains(reason), "{body}: {}", r.text());
    }
}
