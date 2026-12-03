//! docs/specs/sort-field-options AC-6: a field sort's options end to end,
//! Discover's sort among them.

use crate::support::{request, start};

fn search(node: &crate::support::Node, body: &str) -> (u16, String) {
    let r = request(
        node.addr(),
        "POST",
        "/compat-paging-sort/_search",
        Some(body.as_bytes()),
    );
    (r.status, r.text())
}

#[test]
fn discover_s_sort_on_an_unmapped_timestamp_is_answered() {
    let node = start();
    let (status, text) = search(
        &node,
        r#"{"size":1,"sort":[{"@timestamp":{"order":"desc","unmapped_type":"boolean"}}]}"#,
    );
    assert_eq!(status, 200, "{text}");
    assert!(text.contains(r#""sort":[-2147483648]"#), "{text}");
    let (status, text) = search(&node, r#"{"size":1,"sort":[{"@timestamp":"desc"}]}"#);
    assert_eq!(status, 400, "{text}");
    assert!(
        text.contains("No mapping found for [@timestamp] in order to sort on"),
        "{text}"
    );
}

#[test]
fn missing_mode_and_numeric_type_change_the_sort_values() {
    let node = start();
    let (status, text) = search(
        &node,
        r#"{"size":1,"sort":[{"nope":{"unmapped_type":"long","missing":5}},{"_doc":"asc"}]}"#,
    );
    assert_eq!(status, 200, "{text}");
    assert!(text.contains(r#""sort":[5,0]"#), "{text}");
    let (status, text) = search(
        &node,
        r#"{"size":1,"sort":[{"year":{"order":"desc","numeric_type":"double","mode":"max"}},{"_doc":"asc"}]}"#,
    );
    assert_eq!(status, 200, "{text}");
    assert!(text.contains(r#""sort":[2010.0,2]"#), "{text}");
    let (status, text) = search(&node, r#"{"sort":[{"tag":{"mode":"avg"}}]}"#);
    assert_eq!(status, 400, "{text}");
    assert!(
        text.contains("we only support AVG, MEDIAN and SUM on number based fields"),
        "{text}"
    );
}
