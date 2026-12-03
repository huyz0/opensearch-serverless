//! docs/specs/query-multi-match-prefix: `multi_match` of types
//! `phrase_prefix` and `bool_prefix` over a reader node.

use crate::support::{request, start};

fn hits(node: &crate::support::Node, query: &str) -> (u16, String) {
    let body = format!(r#"{{"_source":false,"query":{query}}}"#);
    let r = request(
        node.addr(),
        "POST",
        "/compat-term/_search",
        Some(body.as_bytes()),
    );
    let text = r.text();
    let hits = text
        .split_once(r#""hits":{"total""#)
        .map(|(_, rest)| rest.to_owned())
        .unwrap_or_default();
    (r.status, if r.status == 200 { hits } else { text })
}

// AC-3
#[test]
fn each_prefix_type_answers_as_its_single_field_query() {
    let node = start();
    for (multi, single) in [
        (
            r#"{"multi_match":{"query":"quick bro","fields":["title"],"type":"phrase_prefix"}}"#,
            r#"{"match_phrase_prefix":{"title":"quick bro"}}"#,
        ),
        (
            r#"{"multi_match":{"query":"brown su","fields":["title","tag"],"type":"bool_prefix"}}"#,
            r#"{"match_bool_prefix":{"title":"brown su"}}"#,
        ),
    ] {
        let (status, got) = hits(&node, multi);
        assert_eq!(status, 200, "{multi}: {got}");
        let (_, want) = hits(&node, single);
        assert!(got.contains(r#""_id""#), "{multi}: {got}");
        assert_eq!(got, want, "{multi}");
    }
    // A search-as-you-type box's trailing space ends the last word: no prefix.
    let (status, got) = hits(
        &node,
        r#"{"multi_match":{"query":"quick ","type":"bool_prefix"}}"#,
    );
    assert_eq!(status, 200, "{got}");
    let (_, want) = hits(&node, r#"{"match":{"title":"quick"}}"#);
    assert!(got.contains(r#""_id""#), "{got}");
    assert_eq!(got, want);
}
