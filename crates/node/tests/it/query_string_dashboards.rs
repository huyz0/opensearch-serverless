//! docs/specs/reader-query-string AC-5 and AC-6 and docs/specs/reader-full-text
//! AC-4, over a reader node: the `query_string` and `multi_match` bodies
//! OpenSearch Dashboards' Discover sends are served.

use crate::support::{request, start};

/// The status and `hits.total.value` of a search of `compat-term`.
fn total(node: &crate::support::Node, query: &str) -> (u16, String) {
    let body = format!(r#"{{"track_total_hits":true,"query":{query}}}"#);
    let r = request(
        node.addr(),
        "POST",
        "/compat-term/_search",
        Some(body.as_bytes()),
    );
    let text = r.text();
    let total = text
        .split_once(r#""total":{"value":"#)
        .map(|(_, rest)| rest.chars().take_while(char::is_ascii_digit).collect())
        .unwrap_or_default();
    (r.status, if r.status == 200 { total } else { text })
}

fn discover(query: &str, extra: &str) -> String {
    format!(
        r#"{{"bool":{{"must":[{{"query_string":{{"query":"{query}","analyze_wildcard":true,"time_zone":"Europe/Paris"{extra}}}}}]}}}}"#
    )
}

#[test]
fn discover_s_query_bar_bodies_are_served() {
    let node = start();
    // The bodies the compatibility probe saw refused, over fields this index lacks.
    for (query, extra) in [
        ("status AND 404", ""),
        ("host:www* AND bytes:>1000", r#","default_field":"*""#),
    ] {
        let (status, got) = total(&node, &discover(query, extra));
        assert_eq!(status, 200, "{query}: {got}");
    }
    // An analysed prefix and a date range in the zone find what OpenSearch finds.
    let (status, brown) = total(&node, &discover("title:BRO*", ""));
    // "brown fox" and "Brown sugar".
    assert_eq!((status, brown.as_str()), (200, "2"));
    let (status, quick_brown) = total(
        &node,
        &discover("title:quick-bro*", r#","default_operator":"and""#),
    );
    assert_eq!((status, quick_brown.as_str()), (200, "1"));
    let (status, in_2001) = total(&node, &discover("published:[2001-01-01 TO 2001-12-31]", ""));
    assert_eq!((status, in_2001.as_str()), (200, "1"));
    let (status, day) = total(&node, &discover("published:2001-03-04", ""));
    assert_eq!((status, day.as_str()), (200, "1"));
    // 2002-12-31T23:59:59.999Z is 2003-01-01 in Paris.
    let (_, utc) = total(
        &node,
        r#"{"query_string":{"query":"published:2002-12-31"}}"#,
    );
    assert_eq!(utc, "1");
    let (_, paris) = total(&node, &discover("published:2002-12-31", ""));
    assert_eq!(paris, "0");
    let (_, next) = total(&node, &discover("published:2003-01-01", ""));
    assert_eq!(next, "1");
    let (status, exists) = total(&node, &discover("_exists_:title", ""));
    assert_eq!(status, 200, "{exists}");
}

#[test]
fn discover_s_free_text_multi_match_reads_every_field() {
    let node = start();
    let every = total(&node, r#"{"multi_match":{"query":"brown","fields":["*"]}}"#);
    assert_eq!(every.0, 200, "{every:?}");
    assert_ne!(every.1, "0");
    for body in [
        r#"{"multi_match":{"type":"best_fields","query":"brown","lenient":true}}"#,
        r#"{"multi_match":{"query":"brown"}}"#,
    ] {
        assert_eq!(total(&node, body), every, "{body}");
    }
}
