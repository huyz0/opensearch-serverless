//! docs/specs/search-collapse: `collapse`, end to end over the compat blobs.
//! The index holds ids 1..5: tags animal, animal, manual, food, animal and
//! years 2001, 2002, 2010, 2002, 1999.

use crate::support::{counts, request, start};

fn run(node: &crate::support::Node, body: &str) -> (u16, String) {
    let r = request(
        node.addr(),
        "POST",
        "/compat-term/_search",
        Some(body.as_bytes()),
    );
    (r.status, r.text())
}

fn ids(body: &str) -> Vec<String> {
    body.split(r#""_id":""#)
        .skip(1)
        .map(|s| s[..s.find('"').expect("id")].to_owned())
        .collect()
}

// AC-1
#[test]
fn a_keyword_keeps_the_best_hit_of_each_value() {
    let node = start();
    let (status, body) = run(
        &node,
        r#"{"query":{"match_all":{}},"collapse":{"field":"tag"}}"#,
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(ids(&body), ["1", "3", "4"], "{body}");
    assert!(body.contains(r#""total":{"value":5"#), "{body}");
    assert!(body.contains(r#""fields":{"tag":["animal"]}"#), "{body}");
    assert!(body.contains(r#""fields":{"tag":["manual"]}"#), "{body}");
}

// AC-2
#[test]
fn from_and_size_page_the_groups() {
    let node = start();
    let (_, body) = run(
        &node,
        r#"{"from":1,"size":1,"query":{"match_all":{}},"collapse":{"field":"tag"}}"#,
    );
    assert_eq!(ids(&body), ["3"], "{body}");
    let (_, body) = run(
        &node,
        r#"{"from":2,"size":5,"query":{"match_all":{}},"collapse":{"field":"tag"}}"#,
    );
    assert_eq!(ids(&body), ["4"], "{body}");
}

// AC-3
#[test]
fn a_sort_orders_the_groups_by_their_best_hit() {
    let node = start();
    let (status, body) = run(
        &node,
        r#"{"query":{"match_all":{}},"sort":[{"year":"asc"}],"collapse":{"field":"tag"}}"#,
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(ids(&body), ["5", "4", "3"], "{body}");
    assert!(body.contains(r#""sort":[1999]"#), "{body}");
    assert!(body.contains(r#""fields":{"tag":["food"]}"#), "{body}");
}

// AC-4
#[test]
fn a_number_collapses_the_same_way() {
    let node = start();
    let (status, body) = run(
        &node,
        r#"{"query":{"match_all":{}},"collapse":{"field":"year"}}"#,
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(ids(&body), ["1", "2", "3", "5"], "{body}");
    assert!(body.contains(r#""fields":{"year":[2002]}"#), "{body}");
}

// AC-5
#[test]
fn what_stock_refuses_is_refused() {
    let node = start();
    for (tail, reason) in [
        (
            r#""collapse":{"field":"nope"}"#,
            "no mapping found for `nope` in order to collapse on",
        ),
        (
            r#""collapse":{"field":"title"}"#,
            "unknown type for collapse field `title`, only keywords and numbers are accepted",
        ),
        (
            r#""collapse":{"field":"published"}"#,
            "unknown type for collapse field `published`",
        ),
        (
            r#""collapse":{"field":"tag"},"rescore":{"query":{"rescore_query":{"match_all":{}}}}"#,
            "cannot use `collapse` in conjunction with `rescore`",
        ),
        (
            r#""collapse":{"field":"tag","inner_hits":{"size":1}}"#,
            "[collapse] [inner_hits] needs a [name]",
        ),
        (
            r#""collapse":{"field":"tag"},"sort":["tag"],"search_after":["a"]"#,
            "[collapse] with [search_after] is not supported",
        ),
    ] {
        let (status, body) = run(
            &node,
            &format!(r#"{{"query":{{"match_all":{{}}}},{tail}}}"#),
        );
        assert_eq!(status, 400, "{tail}: {body}");
        assert!(body.contains(reason), "{tail}: {body}");
    }
}

// AC-8
#[test]
fn inner_hits_expand_each_group() {
    let node = start();
    let (status, body) = run(
        &node,
        r#"{"query":{"match_all":{}},"collapse":{"field":"tag","inner_hits":{"name":"by_year","size":2,"sort":[{"year":"asc"}]}}}"#,
    );
    assert_eq!(status, 200, "{body}");
    // Each group's hit, then its own documents by year.
    assert_eq!(ids(&body), ["1", "5", "1", "3", "3", "4", "4"], "{body}");
    assert!(
        body.contains(r#""inner_hits":{"by_year":{"hits":{"total":{"value":3,"relation":"eq"},"max_score":null,"hits":[{"_index":"compat-term","_id":"5","_score":null,"_source":"#),
        "{body}"
    );
    assert!(body.contains(r#""sort":[1999]}"#), "{body}");
    // Two definitions, by score, the second paged and without `_source`.
    let (status, body) = run(
        &node,
        r#"{"query":{"match_all":{}},"collapse":{"field":"year","inner_hits":[{"name":"a","size":1},{"name":"b","from":1,"size":5,"_source":false}]}}"#,
    );
    assert_eq!(status, 200, "{body}");
    assert!(
        body.contains(r#""b":{"hits":{"total":{"value":2,"relation":"eq"},"max_score":1.0,"hits":[{"_index":"compat-term","_id":"4","_score":1.0}]}}}"#),
        "{body}"
    );
    assert!(
        body.contains(r#""inner_hits":{"a":{"hits":{"total":{"value":2,"relation":"eq"},"max_score":1.0,"hits":[{"_index":"compat-term","_id":"2","_score":1.0,"_source":"#),
        "{body}"
    );
    // The search's query and post filter narrow each group.
    let (status, body) = run(
        &node,
        r#"{"query":{"range":{"year":{"gte":2002}}},"post_filter":{"term":{"tag":"animal"}},"collapse":{"field":"tag","inner_hits":{"name":"n"}}}"#,
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(ids(&body), ["2", "2"], "{body}");
    assert!(
        body.contains(r#""n":{"hits":{"total":{"value":1,"relation":"eq"}"#),
        "{body}"
    );
    // Without a query of its own, a group search is its filter alone and scores 0.
    let (status, body) = run(
        &node,
        r#"{"collapse":{"field":"tag","inner_hits":{"name":"n","size":1}}}"#,
    );
    assert_eq!(status, 200, "{body}");
    assert!(
        body.contains(r#""n":{"hits":{"total":{"value":3,"relation":"eq"},"max_score":0.0,"hits":[{"_index":"compat-term","_id":"1","_score":0.0,"#),
        "{body}"
    );
    // A sort holding `_score` keeps the score.
    let (status, body) = run(
        &node,
        r#"{"query":{"match_all":{}},"collapse":{"field":"tag","inner_hits":{"name":"n","size":1,"sort":[{"year":"asc"},"_score"]}}}"#,
    );
    assert_eq!(status, 200, "{body}");
    assert!(body.contains(r#""_id":"5","_score":1.0,"#), "{body}");
    // At most 1,000 group searches: `size` times the definitions.
    let at = |size: usize, definitions: usize| {
        let list = (0..definitions)
            .map(|n| format!(r#"{{"name":"d{n}","size":1}}"#))
            .collect::<Vec<_>>()
            .join(",");
        run(
            &node,
            &format!(r#"{{"size":{size},"collapse":{{"field":"tag","inner_hits":[{list}]}}}}"#),
        )
    };
    assert_eq!(at(500, 2).0, 200);
    let (status, body) = at(1001, 1);
    assert_eq!(status, 400, "{body}");
    assert!(
        body.contains("would run 1001 group searches, over the 1000"),
        "{body}"
    );
    // What this node does not serve beside them.
    for (tail, reason) in [
        (
            r#""collapse":{"field":"tag","inner_hits":{"name":"n","from":90,"size":11}}"#,
            "[collapse] [inner_hits] [n] asks for from + size of [101], over the [100]",
        ),
        (
            r#""query":{"term":{"tag":{"value":"animal","_name":"q"}}},"collapse":{"field":"tag","inner_hits":{"name":"n"}}"#,
            "named queries beside a [collapse] with [inner_hits]",
        ),
        (
            r#""post_filter":{"term":{"tag":{"value":"animal","_name":"q"}}},"collapse":{"field":"tag","inner_hits":{"name":"n"}}"#,
            "named queries beside a [collapse] with [inner_hits]",
        ),
    ] {
        let (status, body) = run(&node, &format!("{{{tail}}}"));
        assert_eq!(status, 400, "{tail}: {body}");
        assert!(body.contains(reason), "{tail}: {body}");
    }
}

// AC-9
#[test]
fn inner_hits_add_no_warm_store_request() {
    let node = start();
    let cost = |body: &str| {
        run(&node, body);
        let before = counts(&node.store);
        run(&node, body);
        counts(&node.store)
            .iter()
            .zip(before.iter())
            .map(|(a, b)| a - b)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        cost(
            r#"{"query":{"match_all":{}},"collapse":{"field":"tag","inner_hits":[{"name":"a"},{"name":"b","sort":["year"]}]}}"#
        ),
        cost(r#"{"query":{"match_all":{}},"collapse":{"field":"tag"}}"#),
    );
}

// AC-7
#[test]
fn a_collapse_adds_no_warm_store_request() {
    let node = start();
    let cost = |body: &str| {
        run(&node, body);
        let before = counts(&node.store);
        run(&node, body);
        counts(&node.store)
            .iter()
            .zip(before.iter())
            .map(|(a, b)| a - b)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        cost(r#"{"query":{"match_all":{}},"collapse":{"field":"tag"}}"#),
        cost(r#"{"query":{"match_all":{}},"docvalue_fields":["tag"]}"#),
    );
}
