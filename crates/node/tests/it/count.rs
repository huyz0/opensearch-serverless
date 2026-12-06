//! docs/specs/count-api: `_count` end to end.

use crate::support::{Node, counts, request, start};
#[cfg(feature = "coordinator")]
use crate::support::{put_shard_copy, put_variant};

#[cfg(feature = "coordinator")]
fn two_shards() -> Node {
    let node = start();
    put_variant(&node.store, "compat-term", "two", |j| {
        j.replace(r#""number_of_shards":1"#, r#""number_of_shards":2"#)
    });
    put_shard_copy(&node.store, "compat-term", "compat-term-uuid", 1);
    node
}

/// `hits.total.value` of `body`, a search response.
fn total_of(body: &str) -> u64 {
    let (_, rest) = body.split_once(r#""total":{"value":"#).expect("a total");
    rest.chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>()
        .parse()
        .expect("a number")
}

fn count_of(node: &Node, index: &str, body: Option<&str>) -> (u16, String) {
    let r = request(
        node.addr(),
        "POST",
        &format!("/{index}/_count"),
        body.map(str::as_bytes),
    );
    (r.status, r.text())
}

fn agrees(node: &Node, index: &str, query: &str) {
    let search = request(
        node.addr(),
        "POST",
        &format!("/{index}/_search"),
        Some(format!(r#"{{"query":{query},"size":0,"track_total_hits":true}}"#).as_bytes()),
    );
    assert_eq!(search.status, 200, "{}", search.text());
    let want = total_of(&search.text());
    let (status, got) = count_of(node, index, Some(&format!(r#"{{"query":{query}}}"#)));
    assert_eq!(status, 200, "{got}");
    let shards = search
        .text()
        .split_once(r#""_shards":"#)
        .expect("shards")
        .1
        .split_once('}')
        .expect("end")
        .0
        .to_owned();
    assert_eq!(
        got,
        format!(r#"{{"count":{want},"_shards":{shards}}}}}"#),
        "{query}"
    );
}

// AC-1
#[test]
fn a_count_equals_the_searchs_exact_total_over_one_shard() {
    let node = start();
    agrees(&node, "compat-term", r#"{"term":{"title":"brown"}}"#);
    agrees(&node, "compat-term", r#"{"match_all":{}}"#);
    agrees(&node, "compat-term", r#"{"term":{"title":"zzzz"}}"#);
}

// AC-2
#[cfg(feature = "coordinator")]
#[test]
fn a_count_equals_the_searchs_exact_total_over_two_shards() {
    let node = two_shards();
    agrees(&node, "two", r#"{"term":{"title":"brown"}}"#);
    agrees(&node, "two", r#"{"match_all":{}}"#);
}

// AC-3
#[test]
fn no_body_an_empty_body_and_match_all_count_everything_by_either_method() {
    let node = start();
    let (_, all) = count_of(&node, "compat-term", Some(r#"{"query":{"match_all":{}}}"#));
    assert!(all.starts_with(r#"{"count":"#), "{all}");
    for body in [None, Some("{}")] {
        assert_eq!(count_of(&node, "compat-term", body), (200, all.clone()));
    }
    let r = request(node.addr(), "GET", "/compat-term/_count", None);
    assert_eq!((r.status, r.text()), (200, all));
}

// AC-4
#[test]
fn an_unknown_index_is_not_found_as_in_a_search() {
    let node = start();
    let (status, body) = count_of(&node, "no-such-index", None);
    assert_eq!(status, 404, "{body}");
    assert!(body.contains("index_not_found_exception"), "{body}");
}

// AC-5
#[test]
fn a_query_the_search_refuses_is_refused_the_same_way() {
    let node = start();
    let q = r#"{"query":{"no_such_query":{}}}"#;
    let search = request(
        node.addr(),
        "POST",
        "/compat-term/_search",
        Some(q.as_bytes()),
    );
    let (status, body) = count_of(&node, "compat-term", Some(q));
    assert_eq!(status, search.status, "{body}");
    assert!(status >= 400, "{body}");
    let kind = |s: &str| {
        s.split_once(r#""type":""#)
            .map(|(_, r)| r.split('"').next().unwrap_or_default().to_owned())
    };
    assert_eq!(kind(&body), kind(&search.text()));
}

// AC-6
#[test]
fn a_body_key_other_than_query_and_an_unknown_parameter_are_refused() {
    let node = start();
    for key in [
        r#""size":1"#,
        r#""from":1"#,
        r#""sort":["_doc"]"#,
        r#""aggs":{"a":{"max":{"field":"n"}}}"#,
    ] {
        let (status, body) = count_of(&node, "compat-term", Some(&format!("{{{key}}}")));
        assert_eq!(status, 400, "{key}: {body}");
        let parsed: serde_json::Value = serde_json::from_str(&body).expect("error JSON");
        let name = key.split('"').nth(1).expect("field name");
        assert_eq!(
            parsed["error"]["type"], "parsing_exception",
            "{key}: {body}"
        );
        assert_eq!(
            parsed["error"]["reason"],
            format!("request does not support [{name}]")
        );
        assert_eq!(parsed["error"]["line"], 1);
        assert_eq!(parsed["error"]["col"], 2);
    }
    let r = request(
        node.addr(),
        "POST",
        "/compat-term/_count?track_total_hits=true",
        None,
    );
    assert_eq!(r.status, 400, "{}", r.text());
}

// AC-7
#[test]
fn a_count_of_an_open_index_makes_no_request_to_the_store() {
    let node = start();
    assert_eq!(count_of(&node, "compat-term", None).0, 200);
    let warm = counts(&node.store);
    assert_eq!(count_of(&node, "compat-term", None).0, 200);
    assert_eq!(counts(&node.store), warm);
}

/// `_count` on `index` with the URL query string `query`.
fn counted(node: &Node, index: &str, query: &str) -> (u16, String) {
    let r = request(
        node.addr(),
        "POST",
        &format!("/{index}/_count{query}"),
        None,
    );
    (r.status, r.text())
}

// AC-8
#[test]
fn min_score_counts_only_what_scores_at_least_it() {
    let node = start();
    let (_, all) = counted(&node, "compat-term", "");
    for kept in ["?min_score=1", "?min_score=-1", "?min_score=0.5"] {
        let (status, body) = counted(&node, "compat-term", kept);
        assert_eq!(status, 200, "{kept}: {body}");
        assert_eq!(body, all, "{kept}");
    }
    let (status, none) = counted(&node, "compat-term", "?min_score=2");
    assert_eq!(status, 200, "{none}");
    assert!(none.starts_with(r#"{"count":0,"#), "{none}");
    for bad in ["?min_score=abc", "?min_score=NaN"] {
        let (status, body) = counted(&node, "compat-term", bad);
        assert_eq!(status, 400, "{bad}: {body}");
        assert!(body.contains("illegal_argument_exception"), "{bad}: {body}");
    }
}

// AC-8
#[cfg(feature = "coordinator")]
#[test]
fn min_score_counts_the_same_over_two_shards() {
    let node = two_shards();
    let (_, all) = counted(&node, "compat-term", "");
    let (status, kept) = counted(&node, "compat-term", "?min_score=1");
    assert_eq!(status, 200, "{kept}");
    assert_eq!(kept, all);
    let (status, none) = counted(&node, "compat-term", "?min_score=2");
    assert_eq!(status, 200, "{none}");
    assert!(none.starts_with(r#"{"count":0,"#), "{none}");
}

#[test]
fn count_cutoff_counts_only_matches_at_or_above_min_score() {
    let node = start();
    for (min, expected, terminated) in [(1, 1, true), (2, 0, false)] {
        let (status, body) = counted(
            &node,
            "compat-term",
            &format!("?terminate_after=1&min_score={min}"),
        );
        assert_eq!(status, 200, "{body}");
        let count: serde_json::Value = serde_json::from_str(&body).expect("JSON");
        assert_eq!(count["count"], expected, "{body}");
        assert_eq!(count["terminated_early"], terminated, "{body}");
    }
}

#[test]
fn count_cutoff_reports_early_termination_at_the_stock_boundary() {
    let node = start();
    let count = |path: &str| {
        let reply = request(node.addr(), "GET", path, None);
        assert_eq!(reply.status, 200, "{}", reply.text());
        serde_json::from_slice::<serde_json::Value>(&reply.body).expect("JSON")
    };

    let path = "/compat-term/_count?q=title:brown%20fox";
    let exact = count(&format!("{path}&terminate_after=0"));
    let total = exact["count"].as_u64().expect("count");
    assert!(total > 1, "fixture must cross the cutoff");
    assert!(exact.get("terminated_early").is_none());
    let before = counts(&node.store);

    let reduced = count(&format!("{path}&terminate_after=1"));
    assert_eq!(reduced["count"], 1);
    assert_eq!(reduced["terminated_early"], true);
    let fits = count(&format!("{path}&terminate_after={total}"));
    assert_eq!(fits["count"], total);
    assert_eq!(fits["terminated_early"], false);
    assert_eq!(counts(&node.store), before);

    let no_matches = count("/compat-term/_count?terminate_after=1&q=title:impossibleresult");
    assert_eq!(no_matches["count"], 0);
    assert_eq!(no_matches["terminated_early"], false);

    let no_shards = count("/missing/_count?terminate_after=1&ignore_unavailable=true");
    assert_eq!(no_shards["count"], 0);
    assert_eq!(
        no_shards.get("terminated_early"),
        Some(&serde_json::Value::Null)
    );
}

#[cfg(feature = "coordinator")]
#[test]
fn count_cutoff_stops_each_shard_independently() {
    let node = two_shards();
    let reply = request(
        node.addr(),
        "POST",
        "/two/_count?q=title:brown%20fox&terminate_after=1",
        None,
    );
    assert_eq!(reply.status, 200, "{}", reply.text());
    let body: serde_json::Value = serde_json::from_slice(&reply.body).expect("JSON");
    assert_eq!(body["_shards"]["successful"], 2);
    assert_eq!(body["count"], 2);
    assert_eq!(body["terminated_early"], true);
}

#[test]
fn count_cutoff_refuses_an_invalid_integer() {
    let node = start();
    for (value, reason) in [
        ("-1", "terminateAfter must be > 0"),
        (
            "bad",
            "Failed to parse int parameter [terminate_after] with value [bad]",
        ),
    ] {
        let reply = request(
            node.addr(),
            "POST",
            &format!("/compat-term/_count?terminate_after={value}"),
            None,
        );
        assert_eq!(reply.status, 400, "{}", reply.text());
        let body: serde_json::Value = serde_json::from_slice(&reply.body).expect("JSON");
        assert_eq!(body["error"]["type"], "illegal_argument_exception");
        assert_eq!(body["error"]["reason"], reason);
    }
}

#[test]
fn count_cutoff_follows_stock_body_score_and_unconsumed_parameter_validation_order() {
    let node = start();
    let call = |query: &str, body: Option<&str>| {
        let r = request(
            node.addr(),
            "POST",
            &format!("/compat-term/_count?{query}"),
            body.map(str::as_bytes),
        );
        assert_eq!(r.status, 400, "{}", r.text());
        serde_json::from_slice::<serde_json::Value>(&r.body).expect("error JSON")
    };

    let bad_score = call("min_score=bad&terminate_after=-1", None);
    assert_eq!(
        bad_score["error"]["reason"],
        "Failed to parse float parameter [min_score] with value [bad]"
    );
    assert_eq!(
        bad_score["error"]["caused_by"]["type"],
        "number_format_exception"
    );

    for url in ["terminate_after=-1", ""] {
        let body = call(url, Some(r#"{"terminate_after":0}"#));
        assert_eq!(body["error"]["type"], "parsing_exception");
        assert_eq!(
            body["error"]["reason"],
            "request does not support [terminate_after]"
        );
        assert_eq!(body["error"]["line"], 1);
        assert_eq!(body["error"]["col"], 2);
    }

    let unknown = call("unexpected=true&terminate_after=-1", None);
    assert_eq!(unknown["error"]["reason"], "terminateAfter must be > 0");
}
