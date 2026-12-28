//! The response's hits written from a real index: whether each hit's
//! `_source` and the total are written, and what filtering reserves.
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

// ARITH: test sizes are small constants; an overflow panics the test, which
// fails it as it should.
#![allow(clippy::arithmetic_side_effects)]

use lucene_analysis::Analyzer;
use oss_testkit::index::{Spec, doc_source};

use super::{write_response, write_response_with};
use crate::dsl::parse_chunks;
use crate::fetch::source_filter::scratch_bytes;
use crate::search::search;

const DOCS: usize = 20;

fn spec() -> Spec {
    Spec::new("hits", DOCS).segments_of(10).padded(40)
}

fn shard() -> crate::test_shard::TestShard {
    crate::test_shard::open(&spec())
}

/// The response body for `body`, and every reservation it made.
fn respond(shard: &crate::test_shard::TestShard, body: &str) -> (String, Vec<usize>) {
    let source = parse_chunks([body.as_bytes()]).expect("parses");
    let hits = search(shard, "idx", &source, &Analyzer::standard(None)).expect("searches");
    let mut out = Vec::new();
    let mut grants = Vec::new();
    write_response(&mut out, shard, "idx", "node", &hits, 0, &mut |n| {
        grants.push(n);
        Ok(())
    })
    .expect("writes");
    (String::from_utf8(out).expect("utf-8"), grants)
}

#[test]
fn each_hit_s_source_is_written_whole_filtered_or_not_at_all() {
    let shard = shard();
    let sorted = r#""sort":[{"n":"asc"}],"size":2"#;
    let (whole, _) = respond(&shard, &format!("{{{sorted}}}"));
    let first = doc_source(&spec(), 0);
    assert!(
        whole.contains(&format!(r#""_source":{first},"sort""#)),
        "{whole}"
    );
    let (none, grants) = respond(&shard, &format!(r#"{{{sorted},"_source":false}}"#));
    assert!(grants.iter().all(|&n| n < first.len()), "{grants:?}");
    assert!(!none.contains("_source"), "{none}");
    assert!(none.contains(r#""_score":null,"sort":[0]"#), "{none}");
    let (some, _) = respond(&shard, &format!(r#"{{{sorted},"_source":"n"}}"#));
    assert!(some.contains(r#""_source":{"n":0},"sort":[0]"#), "{some}");
    assert!(some.contains(r#""_source":{"n":1},"sort":[1]"#), "{some}");
}

#[test]
fn filtering_reserves_its_scratch_once_for_the_largest_source() {
    let shard = shard();
    let (_, whole) = respond(&shard, r#"{"sort":[{"n":"asc"}]}"#);
    let (_, filtered) = respond(&shard, r#"{"sort":[{"n":"asc"}],"_source":["tag","n"]}"#);
    let largest = (0..10)
        .map(|i| doc_source(&spec(), i).len())
        .max()
        .unwrap_or(0);
    let extra: usize = filtered.iter().sum::<usize>() - whole.iter().sum::<usize>();
    // The first hit reserves its scratch, and a later, longer source only
    // what it adds.
    assert!(extra >= scratch_bytes(largest), "{extra} {filtered:?}");
    assert!(extra < 2 * scratch_bytes(largest), "{extra} {filtered:?}");
    // Nothing is reserved that is not needed.
    assert!(!filtered.contains(&0), "{filtered:?}");
}

#[test]
fn highlighting_reserves_its_scratch_once_for_the_largest_source() {
    let shard = shard();
    let (_, whole) = respond(&shard, r#"{"sort":[{"n":"asc"}]}"#);
    let (_, lit) = respond(
        &shard,
        r#"{"sort":[{"n":"asc"}],"highlight":{"fields":{"tag":{"no_match_size":3}}}}"#,
    );
    let largest = (0..10)
        .map(|i| doc_source(&spec(), i).len())
        .max()
        .unwrap_or(0);
    let extra: usize = lit.iter().sum::<usize>() - whole.iter().sum::<usize>();
    // The bound of the largest source, tags `<em>` and `</em>` included.
    assert_eq!(extra, scratch_bytes(largest) + largest * 40, "{lit:?}");
    assert!(!lit.contains(&0), "{lit:?}");
}

#[test]
fn the_total_is_written_only_when_tracked() {
    let shard = shard();
    let (tracked, _) = respond(&shard, r#"{"size":0}"#);
    assert!(
        tracked.contains(r#""hits":{"total":{"value":20,"relation":"eq"},"max_score""#),
        "{tracked}"
    );
    let (capped, _) = respond(&shard, r#"{"size":0,"track_total_hits":5}"#);
    assert!(
        capped.contains(r#""total":{"value":5,"relation":"gte"}"#),
        "{capped}"
    );
    let (untracked, _) = respond(&shard, r#"{"size":0,"track_total_hits":false}"#);
    assert!(untracked.contains(r#""hits":{"max_score""#), "{untracked}");
}

#[test]
fn a_top_hits_is_written_with_its_hits_fetched_like_the_response_s() {
    let shard = shard();
    let (body, _) = respond(
        &shard,
        r#"{"size":0,"aggs":{"t":{"top_hits":{"size":2,"sort":[{"n":"desc"}],"_source":["n"]}}}}"#,
    );
    assert!(
        body.ends_with(
            r#""aggregations":{"t":{"hits":{"total":{"value":20,"relation":"eq"},"max_score":null,"hits":[{"_index":"idx","_id":"doc.19","_score":null,"_source":{"n":19},"sort":[19]},{"_index":"idx","_id":"doc.18","_score":null,"_source":{"n":18},"sort":[18]}]}}}}"#
        ),
        "{body}"
    );
    // By score: the first hit, in whole, with its best score.
    let (body, _) = respond(&shard, r#"{"size":0,"aggs":{"t":{"top_hits":{"size":1}}}}"#);
    let first = doc_source(&spec(), 0);
    assert!(
        body.contains(&format!(
            r#""t":{{"hits":{{"total":{{"value":20,"relation":"eq"}},"max_score":1.0,"hits":[{{"_index":"idx","_id":"doc.0","_score":1.0,"_source":{first}}}]}}}}"#
        )),
        "{body}"
    );
    // Nothing matched: no hits, no best score.
    let (body, _) = respond(
        &shard,
        r#"{"size":0,"query":{"term":{"tag":"none"}},"aggs":{"t":{"top_hits":{}}}}"#,
    );
    assert!(
        body.ends_with(
            r#""aggregations":{"t":{"hits":{"total":{"value":0,"relation":"eq"},"max_score":null,"hits":[]}}}}"#
        ),
        "{body}"
    );
}

#[test]
fn explained_top_hits_name_their_shard_and_node() {
    let shard = shard();
    let (body, _) = respond(
        &shard,
        r#"{"size":0,"aggs":{"t":{"top_hits":{"size":1,"explain":true,"_source":false}}}}"#,
    );
    assert!(
        body.contains(r#""hits":[{"_shard":"[idx][0]","_node":"node","_index":"idx","_id":"doc.0","_score":1.0,"_explanation":{"#),
        "{body}"
    );
}

#[test]
fn the_response_and_its_top_hits_share_the_fetch_buffers() {
    let shard = shard();
    let (_, alone) = respond(&shard, r#"{"sort":[{"n":"asc"}],"size":3,"_source":["n"]}"#);
    let (_, with_top) = respond(
        &shard,
        r#"{"sort":[{"n":"asc"}],"size":3,"_source":["n"],
            "aggs":{"t":{"top_hits":{"sort":[{"n":"asc"}],"size":3,"_source":["n"]}},
                    "u":{"top_hits":{"sort":[{"n":"desc"}],"size":3,"_source":["n"]}}}}"#,
    );
    // The same three sources again reserve nothing; the later, larger ones
    // only what they add to the buffers.
    let (alone, with_top): (usize, usize) = (alone.iter().sum(), with_top.iter().sum());
    assert!(with_top >= alone, "{with_top} {alone}");
    let largest = (0..20)
        .map(|i| doc_source(&spec(), i).len())
        .max()
        .unwrap_or(0);
    // Filtering's scratch is reserved once for the whole response.
    let (_, one_list) = respond(
        &shard,
        r#"{"size":0,"aggs":{"t":{"top_hits":{"sort":[{"n":"asc"}],"size":3,"_source":["n"]}}}}"#,
    );
    assert_eq!(
        one_list.iter().sum::<usize>(),
        alone,
        "a list alone reserves what the response's hits do"
    );
    assert!(
        with_top < alone + 2 * (largest + scratch_bytes(largest)),
        "{with_top}"
    );
}

#[test]
fn a_point_in_time_search_names_its_view_first() {
    let shard = shard();
    let source = parse_chunks([b"{}".as_slice()]).expect("parses");
    let hits = search(&shard, "idx", &source, &Analyzer::standard(None)).expect("searches");
    let mut with = Vec::new();
    write_response_with(
        &mut with,
        &shard,
        "idx",
        "node",
        &hits,
        0,
        Some(("pit_id", "a\"b")),
        &mut |_| Ok(()),
    )
    .expect("writes");
    let with = String::from_utf8(with).expect("utf-8");
    assert!(with.starts_with(r#"{"pit_id":"a\"b","took":0,"#), "{with}");
    let mut without = Vec::new();
    write_response(&mut without, &shard, "idx", "node", &hits, 0, &mut |_| {
        Ok(())
    })
    .expect("writes");
    let without = String::from_utf8(without).expect("utf-8");
    assert!(without.starts_with(r#"{"took":0,"#), "{without}");
    assert_eq!(with.replacen(r#""pit_id":"a\"b","#, "", 1), without);
    let mut scroll = Vec::new();
    write_response_with(
        &mut scroll,
        &shard,
        "idx",
        "node",
        &hits,
        0,
        Some(("_scroll_id", "s1")),
        &mut |_| Ok(()),
    )
    .expect("writes");
    let scroll = String::from_utf8(scroll).expect("utf-8");
    assert_eq!(scroll.replacen(r#""_scroll_id":"s1","#, "", 1), without);
}
