//! docs/specs/search-term-suggest: the `term` suggester through `_search`.

use crate::support::{counts, request, start};
#[cfg(feature = "coordinator")]
use crate::support::{put_shard_copy, put_variant};

fn search(node: &crate::support::Node, path: &str, body: &str) -> (u16, String) {
    let r = request(node.addr(), "POST", path, Some(body.as_bytes()));
    let text = r.text();
    (r.status, text)
}

const QUIK: &str = r#"{"suggest":{"s":{"text":"Quik fux","term":{"field":"title"}}}}"#;

// AC-2
#[test]
fn a_suggestion_alone_answers_its_options_and_no_hits() {
    let node = start();
    let (status, body) = search(&node, "/compat-term/_search", QUIK);
    assert_eq!(status, 200, "{body}");
    // `quik` is one insertion from `quick`, in two documents; `fux` is
    // shorter than `min_word_length`.
    assert!(
        body.ends_with(concat!(
            r#""hits":{"total":{"value":0,"relation":"eq"},"max_score":null,"hits":[]},"#,
            r#""suggest":{"s":[{"text":"quik","offset":0,"length":4,"options":[{"text":"quick","score":0.75,"freq":2}]},"#,
            r#"{"text":"fux","offset":5,"length":3,"options":[]}]}}"#
        )),
        "{body}"
    );
    let (_, typed) = search(&node, "/compat-term/_search?typed_keys=true", QUIK);
    assert!(typed.contains(r#""suggest":{"term#s":["#), "{typed}");
}

// AC-2
#[test]
fn a_suggestion_beside_a_query_comes_after_its_hits_and_aggregations() {
    let node = start();
    let body = r#"{"size":1,"query":{"match":{"title":"fox"}},"aggs":{"t":{"terms":{"field":"tag"}}},
        "suggest":{"text":"quik","s":{"term":{"field":"title","size":1}}}}"#;
    let (status, body) = search(&node, "/compat-term/_search", body);
    assert_eq!(status, 200, "{body}");
    assert!(
        body.contains(r#""total":{"value":2,"relation":"eq"}"#),
        "{body}"
    );
    let aggs = body.find(r#""aggregations":"#).expect("aggregations");
    let suggest = body.find(r#""suggest":"#).expect("suggest");
    assert!(aggs < suggest, "{body}");
}

// AC-4
#[cfg(feature = "coordinator")]
#[test]
fn the_shards_of_an_index_merge_their_options() {
    let node = start();
    put_variant(&node.store, "compat-term", "two", |j| {
        j.replace(r#""number_of_shards":1"#, r#""number_of_shards":2"#)
    });
    put_shard_copy(&node.store, "compat-term", "compat-term-uuid", 1);
    let (status, body) = search(&node, "/two/_search", QUIK);
    assert_eq!(status, 200, "{body}");
    // Each shard holds the same documents: the frequencies add.
    assert!(
        body.contains(r#""options":[{"text":"quick","score":0.75,"freq":4}]"#),
        "{body}"
    );
    assert!(
        body.contains(r#""total":{"value":0,"relation":"eq"}"#),
        "{body}"
    );
}

// AC-3
#[test]
fn an_unmapped_field_and_other_suggesters_are_refused() {
    let node = start();
    let (status, body) = search(
        &node,
        "/compat-term/_search",
        r#"{"suggest":{"s":{"text":"x","term":{"field":"nope"}}}}"#,
    );
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("no mapping found for field [nope]"), "{body}");
    let (status, body) = search(
        &node,
        "/compat-term/_search",
        r#"{"suggest":{"s":{"text":"x","completion":{"field":"title"}}}}"#,
    );
    assert_eq!(status, 400, "{body}");
    assert!(
        body.contains("the [completion] suggester is not supported by this node yet"),
        "{body}"
    );
}

// AC-5
#[test]
fn a_warm_suggestion_makes_no_request() {
    let node = start();
    let (status, first) = search(&node, "/compat-term/_search", QUIK);
    assert_eq!(status, 200, "{first}");
    let warm = counts(&node.store);
    let (_, again) = search(&node, "/compat-term/_search", QUIK);
    assert_eq!(counts(&node.store), warm);
    // `took` aside, the answer is the same.
    let tail = |b: &str| b[b.find(r#""timed_out""#).expect("body")..].to_owned();
    assert_eq!(tail(&again), tail(&first));
}

// AC-4
#[cfg(feature = "coordinator")]
#[test]
fn indices_that_analyse_the_text_apart_fail_the_reduce_as_stock_fails() {
    let node = start();
    put_variant(&node.store, "compat-term", "kw", |j| {
        j.replace(
            r#"\"title\":{\"type\":\"text\"}"#,
            r#"\"title\":{\"type\":\"keyword\"}"#,
        )
    });
    // Two terms in one index, the whole text in the other.
    let (status, body) = search(&node, "/compat-term,kw/_search", QUIK);
    assert_eq!(status, 500, "{body}");
    assert!(
        body.contains(r#""type":"search_phase_execution_exception""#),
        "{body}"
    );
    assert!(
        body.contains("Suggest entries have different sizes"),
        "{body}"
    );
}
