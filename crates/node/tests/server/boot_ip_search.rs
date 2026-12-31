//! docs/specs/ip-queries: a booted node writes an `ip` field and serves its
//! term, CIDR, terms, range, match and exists queries, its `fields` and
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

/// Document `n`'s address; the sixth has none.
const DOCS: [(u32, Option<&str>); 6] = [
    (1, Some("192.168.1.10")),
    (2, Some("192.168.2.20")),
    (3, Some("10.0.0.1")),
    (4, Some("2001:DB8::1")),
    (5, Some("::ffff:10.0.0.2")),
    (6, None),
];

/// The zone of an address: `dc` for 10/8, `v6` for IPv6 text, else `lan`.
fn zone(ip: &str) -> &'static str {
    if ip.contains("10.0.0.") {
        "dc"
    } else if ip.contains(':') {
        "v6"
    } else {
        "lan"
    }
}

fn written(node: &Node) {
    written_into(node, "hosts", 1);
}

fn written_into(node: &Node, index: &str, shards: u32) {
    let mapping = r#"{"mappings":{"properties":{"ip":{"type":"ip"},"n":{"type":"integer"},"zone":{"type":"keyword"}}}}"#;
    let mapping = mapping.replacen(
        "{\"mappings\"",
        &format!("{{\"settings\":{{\"number_of_shards\":{shards}}},\"mappings\""),
        1,
    );
    let made = call(node, "PUT", &format!("/{index}"), Some(&mapping));
    assert_eq!(made.status, 200, "{}", made.text());
    let mut body = String::new();
    for (n, ip) in DOCS {
        body.push_str(&format!("{{\"index\":{{\"_id\":\"{n}\"}}}}\n"));
        match ip {
            Some(ip) => body.push_str(&format!(
                "{{\"n\":{n},\"zone\":\"{}\",\"ip\":\"{ip}\"}}\n",
                zone(ip)
            )),
            None => body.push_str(&format!("{{\"n\":{n},\"zone\":\"lan\"}}\n")),
        }
    }
    let r = call(
        node,
        "POST",
        &format!("/{index}/_bulk?refresh=true"),
        Some(&body),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(r.text().contains("\"errors\":false"), "{}", r.text());
}

fn search(node: &Node, body: &str) -> support::Reply {
    call(node, "POST", "/hosts/_search", Some(body))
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

fn refusal(node: &Node, body: &str) -> String {
    let r = search(node, body);
    assert_eq!(r.status, 400, "{body}: {}", r.text());
    r.text()
}

#[test]
fn an_ip_field_is_searched_by_address_block_set_and_range() {
    let dir = TempDir::new("boot-ip-search");
    let node = boot(dir.path());
    written(&node);
    for (query, want) in [
        (r#"{"term":{"ip":"192.168.1.10"}}"#, vec![1]),
        (r#"{"term":{"ip":"::ffff:192.168.1.10"}}"#, vec![1]),
        (r#"{"term":{"ip":"2001:db8:0::1"}}"#, vec![4]),
        (r#"{"term":{"ip":"192.168.0.0/16"}}"#, vec![1, 2]),
        (r#"{"term":{"ip":"10.0.0.0/8"}}"#, vec![3, 5]),
        (r#"{"term":{"ip":"2001:db8::/32"}}"#, vec![4]),
        (r#"{"term":{"ip":"0.0.0.0/0"}}"#, vec![1, 2, 3, 5]),
        (r#"{"term":{"ip":"::/0"}}"#, vec![1, 2, 3, 4, 5]),
        (r#"{"match":{"ip":"10.0.0.1"}}"#, vec![3]),
        (
            r#"{"terms":{"ip":["10.0.0.1","2001:db8::1","192.168.2.0/24"]}}"#,
            vec![2, 3, 4],
        ),
        (r#"{"terms":{"ip":["10.0.0.2"]}}"#, vec![5]),
        (
            r#"{"terms":{"ip":["10.0.0.0/31","192.168.1.0/24"]}}"#,
            vec![1, 3],
        ),
        (
            r#"{"range":{"ip":{"gte":"10.0.0.0","lt":"10.0.0.2"}}}"#,
            vec![3],
        ),
        (r#"{"range":{"ip":{"gt":"192.168.1.10"}}}"#, vec![2, 4]),
        (r#"{"range":{"ip":{"lte":"10.0.0.2"}}}"#, vec![3, 5]),
        (
            r#"{"range":{"ip":{"gt":"ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff"}}}"#,
            vec![],
        ),
        (r#"{"range":{"ip":{"lt":"::"}}}"#, vec![]),
        (r#"{"exists":{"field":"ip"}}"#, vec![1, 2, 3, 4, 5]),
    ] {
        assert_eq!(ids(&node, query), want, "{query}");
    }
}

#[test]
fn an_ip_field_is_fetched_as_its_canonical_text() {
    let dir = TempDir::new("boot-ip-fetch");
    let node = boot(dir.path());
    written(&node);
    for fetch in [r#""docvalue_fields":["ip"]"#, r#""fields":["ip"]"#] {
        let body = format!(
            r#"{{"_source":false,"sort":["n"],"query":{{"terms":{{"n":[4,5]}}}},{fetch}}}"#
        );
        let r = search(&node, &body);
        assert_eq!(r.status, 200, "{}", r.text());
        let text = r.text();
        assert!(
            text.contains(r#""fields":{"ip":["2001:db8::1"]}"#),
            "{text}"
        );
        assert!(text.contains(r#""fields":{"ip":["10.0.0.2"]}"#), "{text}");
    }
    let r = search(&node, r#"{"fields":[{"field":"ip","format":"x"}]}"#);
    assert_eq!(r.status, 400, "{}", r.text());
    assert!(
        r.text()
            .contains("Field [ip] of type [ip] doesn't support formats."),
        "{}",
        r.text()
    );
}

#[test]
fn bad_addresses_and_unserved_uses_are_refused() {
    let dir = TempDir::new("boot-ip-refused");
    let node = boot(dir.path());
    written(&node);
    for (body, reason) in [
        (
            r#"{"query":{"term":{"ip":"nope"}}}"#,
            "'nope' is not an IP string literal.",
        ),
        (
            r#"{"query":{"terms":{"ip":["10.0.0.1","1.2.3"]}}}"#,
            "'1.2.3' is not an IP string literal.",
        ),
        (
            r#"{"query":{"range":{"ip":{"gte":"10.0.0.256"}}}}"#,
            "'10.0.0.256' is not an IP string literal.",
        ),
        (
            r#"{"query":{"term":{"ip":"10.0.0.0/33"}}}"#,
            "Illegal prefix length [33] in [10.0.0.0/33]. Must be 0-32 for IPv4 ranges, 0-128 for IPv6 ranges",
        ),
        (
            r#"{"query":{"term":{"ip":"10.0.0.0/8/9"}}}"#,
            "Expected [ip/prefix] but was [10.0.0.0/8/9]",
        ),
        (
            r#"{"query":{"term":{"ip":"10.0.0.0/x"}}}"#,
            r#"For input string: \"x\""#,
        ),
        (
            r#"{"query":{"term":{"ip":"::ffff:10.0.0.0/8"}}}"#,
            "CIDR notation is not allowed with IPv6-mapped IPv4 address [::ffff:10.0.0.0 as it",
        ),
        (
            r#"{"sort":["ip"],"search_after":["10.0.0"]}"#,
            "'10.0.0' is not an IP string literal.",
        ),
        (
            r#"{"sort":[{"ip":{"mode":"avg"}}]}"#,
            "we only support AVG, MEDIAN and SUM on number based fields",
        ),
        (
            r#"{"size":0,"aggs":{"a":{"avg":{"field":"ip"}}}}"#,
            "Field [ip] of type [ip] is not supported for aggregation [avg]",
        ),
        (
            r#"{"size":0,"aggs":{"t":{"terms":{"field":"ip","include":"10.*"}}}}"#,
            "[include] of the ip field [ip] is not supported by this node yet",
        ),
        (
            r#"{"size":0,"aggs":{"t":{"composite":{"sources":[{"ip":{"terms":{"field":"ip"}}}]}}}}"#,
            "aggregating an [ip] field [ip] is not supported by this node yet",
        ),
    ] {
        let text = refusal(&node, body);
        assert!(text.contains(reason), "{body}: {text}");
    }
}

#[test]
fn an_ip_field_is_bucketed_and_counted_by_address() {
    let dir = TempDir::new("boot-ip-aggs");
    let node = boot(dir.path());
    // Two shards: each bucket's key is merged across them.
    written_into(&node, "hosts", 2);
    let r = search(
        &node,
        r#"{"size":0,"aggs":{"t":{"terms":{"field":"ip","order":{"_key":"asc"}}},"c":{"cardinality":{"field":"ip"}},"z":{"terms":{"field":"zone","order":{"_key":"asc"}},"aggs":{"ips":{"terms":{"field":"ip"},"aggs":{"top":{"max":{"field":"n"}}}}}}}}"#,
    );
    assert_eq!(r.status, 200, "{}", r.text());
    let text = r.text();
    // By the addresses' bytes: IPv4 mapped into IPv6 sorts before 2001:db8::.
    assert!(
        text.contains(
            r#""t":{"doc_count_error_upper_bound":0,"sum_other_doc_count":0,"buckets":[{"key":"10.0.0.1","doc_count":1},{"key":"10.0.0.2","doc_count":1},{"key":"192.168.1.10","doc_count":1},{"key":"192.168.2.20","doc_count":1},{"key":"2001:db8::1","doc_count":1}]}"#
        ),
        "{text}"
    );
    assert!(text.contains(r#""_shards":{"total":2,"#), "{text}");
    assert!(text.contains(r#""c":{"value":5}"#), "{text}");
    assert!(
        text.contains(
            r#"{"key":"dc","doc_count":2,"ips":{"doc_count_error_upper_bound":0,"sum_other_doc_count":0,"buckets":[{"key":"10.0.0.1","doc_count":1,"top":{"value":3.0}},{"key":"10.0.0.2","doc_count":1,"top":{"value":5.0}}]}}"#
        ),
        "{text}"
    );
}

#[test]
fn an_ip_and_a_keyword_field_count_their_values() {
    let dir = TempDir::new("boot-ip-value-count");
    let node = boot(dir.path());
    // Two shards: each count is summed across them.
    written_into(&node, "hosts", 2);
    let r = search(
        &node,
        r#"{"size":0,"aggs":{"v":{"value_count":{"field":"ip"}},"k":{"value_count":{"field":"zone"}},"z":{"terms":{"field":"zone","order":{"_key":"asc"}},"aggs":{"c":{"value_count":{"field":"ip"}}}},"h":{"histogram":{"field":"n","interval":3},"aggs":{"c":{"value_count":{"field":"zone"}}}}}}"#,
    );
    assert_eq!(r.status, 200, "{}", r.text());
    let text = r.text();
    // The sixth document has a zone and no address.
    assert!(text.contains(r#""v":{"value":5}"#), "{text}");
    assert!(text.contains(r#""k":{"value":6}"#), "{text}");
    for bucket in [
        r#"{"key":"dc","doc_count":2,"c":{"value":2}}"#,
        r#"{"key":"lan","doc_count":3,"c":{"value":2}}"#,
        r#"{"key":"v6","doc_count":1,"c":{"value":1}}"#,
        r#"{"key":0.0,"doc_count":2,"c":{"value":2}}"#,
        r#"{"key":3.0,"doc_count":3,"c":{"value":3}}"#,
        r#"{"key":6.0,"doc_count":1,"c":{"value":1}}"#,
    ] {
        assert!(text.contains(bucket), "{bucket}: {text}");
    }
}

#[test]
fn a_value_count_counts_each_documents_distinct_values() {
    let dir = TempDir::new("boot-ip-value-count-multi");
    let node = boot(dir.path());
    let made = call(
        &node,
        "PUT",
        "/multi",
        Some(
            r#"{"mappings":{"properties":{"ip":{"type":"ip"},"zone":{"type":"keyword"},"g":{"type":"keyword"}}}}"#,
        ),
    );
    assert_eq!(made.status, 200, "{}", made.text());
    let body = concat!(
        "{\"index\":{\"_id\":\"1\"}}\n",
        "{\"g\":\"a\",\"zone\":[\"x\",\"x\",\"y\"],\"ip\":[\"10.0.0.1\",\"10.0.0.2\",\"10.0.0.1\"]}\n",
        "{\"index\":{\"_id\":\"2\"}}\n",
        "{\"g\":\"a\"}\n",
        "{\"index\":{\"_id\":\"3\"}}\n",
        "{\"g\":\"b\",\"zone\":\"z\",\"ip\":\"::1\"}\n",
    );
    let r = call(&node, "POST", "/multi/_bulk?refresh=true", Some(body));
    assert!(r.text().contains("\"errors\":false"), "{}", r.text());
    let r = call(
        &node,
        "POST",
        "/multi/_search",
        Some(
            r#"{"size":0,"aggs":{"z":{"value_count":{"field":"zone"}},"i":{"value_count":{"field":"ip"}},"g":{"terms":{"field":"g","order":{"_key":"asc"}},"aggs":{"z":{"value_count":{"field":"zone"}},"i":{"value_count":{"field":"ip"}}}}}}"#,
        ),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    let text = r.text();
    // A repeated value counts once, as a sorted set holds it once.
    assert!(text.contains(r#""z":{"value":3}"#), "{text}");
    assert!(text.contains(r#""i":{"value":3}"#), "{text}");
    assert!(
        text.contains(r#"{"key":"a","doc_count":2,"i":{"value":2},"z":{"value":2}}"#)
            || text.contains(r#"{"key":"a","doc_count":2,"z":{"value":2},"i":{"value":2}}"#),
        "{text}"
    );
    assert!(
        text.contains(r#"{"key":"b","doc_count":1,"i":{"value":1},"z":{"value":1}}"#)
            || text.contains(r#"{"key":"b","doc_count":1,"z":{"value":1},"i":{"value":1}}"#),
        "{text}"
    );
}

#[test]
fn an_ip_range_counts_addresses_in_ranges_and_blocks() {
    let dir = TempDir::new("boot-ip-range");
    let node = boot(dir.path());
    written_into(&node, "hosts", 2);
    let r = search(
        &node,
        r#"{"size":0,"aggs":{"r":{"ip_range":{"field":"ip","ranges":[{"to":"10.0.0.2"},{"from":"10.0.0.2"},{"mask":"192.168.0.0/16"},{"key":"v6","mask":"2001:db8::/32"}]},"aggs":{"top":{"max":{"field":"n"}}}},"k":{"ip_range":{"field":"ip","keyed":true,"ranges":[{"mask":"10.0.0.0/8"}]}},"u":{"ip_range":{"field":"nope","ranges":[{"to":"1.2.3.4"}]}}}}"#,
    );
    assert_eq!(r.status, 200, "{}", r.text());
    let text = r.text();
    assert!(
        text.contains(
            r#""r":{"buckets":[{"key":"*-10.0.0.2","to":"10.0.0.2","doc_count":1,"top":{"value":3.0}},{"key":"10.0.0.2-*","from":"10.0.0.2","doc_count":4,"top":{"value":5.0}},{"key":"192.168.0.0/16","from":"192.168.0.0","to":"192.169.0.0","doc_count":2,"top":{"value":2.0}},{"key":"v6","from":"2001:db8::","to":"2001:db9::","doc_count":1,"top":{"value":4.0}}]}"#
        ),
        "{text}"
    );
    assert!(
        text.contains(
            r#""k":{"buckets":{"10.0.0.0/8":{"from":"10.0.0.0","to":"11.0.0.0","doc_count":2}}}"#
        ),
        "{text}"
    );
    assert!(
        text.contains(r#""u":{"buckets":[{"key":"*-1.2.3.4","to":"1.2.3.4","doc_count":0}]}"#),
        "{text}"
    );
    let r = search(
        &node,
        r#"{"size":0,"aggs":{"r":{"ip_range":{"field":"zone","ranges":[{"to":"1.2.3.4"}]}}}}"#,
    );
    assert_eq!(r.status, 400, "{}", r.text());
    assert!(
        r.text()
            .contains("Field [zone] of type [keyword] is not supported for aggregation [ip_range]"),
        "{}",
        r.text()
    );
}

/// The ids and sort values of a search sorted by `sort`.
fn sorted(node: &Node, sort: &str, after: &str) -> (Vec<u32>, String) {
    let body = format!(r#"{{"size":10,"_source":false,"sort":{sort}{after}}}"#);
    let r = search(node, &body);
    assert_eq!(r.status, 200, "{body}: {}", r.text());
    let text = r.text();
    let ids = text
        .split("\"_id\":\"")
        .skip(1)
        .filter_map(|s| s.split('"').next()?.parse().ok())
        .collect();
    (ids, text)
}

#[test]
fn an_ip_field_sorts_by_its_bytes_and_pages_after_an_address() {
    let dir = TempDir::new("boot-ip-sort");
    let node = boot(dir.path());
    written_into(&node, "hosts", 2);
    let (ids, text) = sorted(&node, r#"["ip"]"#, "");
    // IPv4 mapped into IPv6 sorts before 2001:db8::, a missing address last.
    assert_eq!(ids, [3, 5, 1, 2, 4, 6], "{text}");
    assert!(text.contains(r#""sort":["10.0.0.1"]"#), "{text}");
    assert!(text.contains(r#""sort":["2001:db8::1"]"#), "{text}");
    assert!(text.contains(r#""sort":[null]"#), "{text}");
    let (ids, _) = sorted(&node, r#"[{"ip":"desc"}]"#, "");
    assert_eq!(ids, [4, 2, 1, 5, 3, 6]);
    let (ids, _) = sorted(&node, r#"[{"ip":{"order":"asc","missing":"_first"}}]"#, "");
    assert_eq!(ids, [6, 3, 5, 1, 2, 4]);
    let (ids, _) = sorted(
        &node,
        r#"["ip"]"#,
        r#","search_after":["::ffff:192.168.1.10"]"#,
    );
    assert_eq!(ids, [2, 4, 6]);
}
