//! docs/specs/search-phrase-suggest: the `phrase` suggester through `_search`.

use crate::support::{counts, request, start};
#[cfg(feature = "coordinator")]
use crate::support::{put_shard_copy, put_variant};

fn search(node: &crate::support::Node, path: &str, body: &str) -> (u16, String) {
    let r = request(node.addr(), "POST", path, Some(body.as_bytes()));
    let text = r.text();
    (r.status, text)
}

const QUIK: &str = r#"{"suggest":{"s":{"text":"quik fux","phrase":{"field":"title","max_errors":2,"direct_generator":[{"field":"title","min_word_length":1}],"highlight":{"pre_tag":"<b>","post_tag":"</b>"}}}}}"#;

// AC-6
#[test]
fn a_phrase_beside_a_term_suggestion_is_written_by_name() {
    let node = start();
    let body = r#"{"suggest":{"text":"quik fux",
        "w":{"term":{"field":"title"}},
        "p":{"phrase":{"field":"title","max_errors":2,"direct_generator":[{"field":"title","min_word_length":1}]}}}}"#;
    let (status, out) = search(&node, "/compat-term/_search?typed_keys=true", body);
    assert_eq!(status, 200, "{out}");
    let p = out.find(r#""phrase#p":[{"text":"quik fux","offset":0,"length":8"#);
    let w = out.find(r#""term#w":["#);
    assert!(p.is_some() && w.is_some(), "{out}");
    // By name: `p` before `w`.
    assert!(p < w, "{out}");
    assert!(out.contains(r#"{"text":"quick fox","score":"#), "{out}");
    assert!(
        out.contains(r#""total":{"value":0,"relation":"eq"}"#),
        "{out}"
    );
}

// AC-6
#[test]
fn the_highlight_tags_the_changed_words() {
    let node = start();
    let (status, out) = search(&node, "/compat-term/_search", QUIK);
    assert_eq!(status, 200, "{out}");
    assert!(out.contains(r#""highlighted":"<b>quick fox</b>""#), "{out}");
}

// AC-6
#[test]
fn a_warm_suggestion_makes_no_request() {
    let node = start();
    let (status, first) = search(&node, "/compat-term/_search", QUIK);
    assert_eq!(status, 200, "{first}");
    let warm = counts(&node.store);
    let (_, again) = search(&node, "/compat-term/_search", QUIK);
    assert_eq!(counts(&node.store), warm);
    let tail = |b: &str| b[b.find(r#""timed_out""#).expect("body")..].to_owned();
    assert_eq!(tail(&again), tail(&first));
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
    let (_, one) = search(&node, "/compat-term/_search", QUIK);
    let (status, two) = search(&node, "/two/_search", QUIK);
    assert_eq!(status, 200, "{two}");
    // The same documents in each shard: the merged options are the one
    // shard's, by text, with the best score.
    let options = |b: &str| b[b.find(r#""options""#).expect("options")..].to_owned();
    assert_eq!(options(&two), options(&one), "{two}");
}

// AC-3
#[test]
fn an_unmapped_field_and_a_collate_are_refused() {
    let node = start();
    let (status, body) = search(
        &node,
        "/compat-term/_search",
        r#"{"suggest":{"s":{"text":"x","phrase":{"field":"nope"}}}}"#,
    );
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("no mapping found for field [nope]"), "{body}");
    let (status, body) = search(
        &node,
        "/compat-term/_search",
        r#"{"suggest":{"s":{"text":"x","phrase":{"field":"title","collate":{"query":{"source":{"match_all":{}}}}}}}}"#,
    );
    assert_eq!(status, 400, "{body}");
    assert!(
        body.contains("a phrase suggestion's [collate] is not supported by this node yet"),
        "{body}"
    );
}
