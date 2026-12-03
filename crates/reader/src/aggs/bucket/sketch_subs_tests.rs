//! `cardinality`, `percentiles`, `percentile_ranks` and
//! `median_absolute_deviation` under bucket aggregations
//! (docs/specs/sketch-sub-aggs), run on a real index of four segments.
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

// ARITH: test sizes are small constants; an overflow panics the test, which
// fails it as it should.
#![allow(clippy::arithmetic_side_effects)]

use crate::aggs::bucket::query_ranges::QueryRanges;
use std::sync::Arc;

use lucene_analysis::Analyzer;
use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{Emulator, PooledStore, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_testkit::index::{Spec, blobs};

use crate::aggs::metric::write_aggregations;
use crate::aggs::partial::Partial;
use crate::dsl::parse_chunks;
use crate::search::{ShardError, search};
use crate::{OpenShard, open_shard};

const DOCS: usize = 200;

fn shard(name: &str) -> OpenShard<Emulator> {
    let config = BudgetConfig::new(4 << 20)
        .with_pool(Pool::Transport, 4 << 20)
        .expect("fits");
    let budget = MemoryBudget::new(&config);
    let buffers = BufferPool::new(&budget, Pool::Transport, SMALL_BUFFER, 8).expect("fits");
    let store = PooledStore::new(Emulator::new(64 << 20, 1), buffers);
    for (key, bytes) in blobs("", &Spec::new(name, DOCS).segments_of(50).with_texts(1)) {
        store.put(&key, &mut SliceSource::new(&bytes)).expect("put");
    }
    let cache = Arc::new(PageCache::new(PageCacheConfig::default()).expect("page cache"));
    open_shard(Arc::new(store), cache, "", name, 0).expect("opens")
}

fn run(shard: &OpenShard<Emulator>, body: &str) -> Result<Vec<Partial>, ShardError> {
    let source = parse_chunks([body.as_bytes()]).expect("parses");
    search(shard, "idx", &source, &Analyzer::standard(None)).map(|h| h.aggregations)
}

fn written(shard: &OpenShard<Emulator>, body: &str) -> String {
    let parts = run(shard, body).expect("searches");
    let mut out = Vec::new();
    write_aggregations(&mut out, &parts).expect("writes");
    String::from_utf8(out).expect("utf-8")
}

// AC-1
#[test]
fn each_bucket_answers_its_own_sketch() {
    let shard = shard("sketch-histogram");
    // `n` is 0 to 199: each half holds 100 distinct values whose median is
    // 49.5 above its start, and whose deviations from it have a median of 25.
    assert_eq!(
        written(
            &shard,
            r#"{"size":0,"aggs":{"h":{"histogram":{"field":"n","interval":100},"aggs":{
                "p":{"percentiles":{"field":"n","percents":[50]}},
                "r":{"percentile_ranks":{"field":"n","values":[100]}},
                "c":{"cardinality":{"field":"n"}},
                "m":{"median_absolute_deviation":{"field":"n"}}}}}}"#
        ),
        concat!(
            r#","aggregations":{"h":{"buckets":["#,
            r#"{"key":0.0,"doc_count":100,"p":{"values":{"50.0":49.5}},"#,
            r#""r":{"values":{"100.0":100.0}},"c":{"value":100},"m":{"value":25.0}},"#,
            r#"{"key":100.0,"doc_count":100,"p":{"values":{"50.0":149.5}},"#,
            r#""r":{"values":{"100.0":0.5}},"c":{"value":100},"m":{"value":25.0}}]}}"#
        )
    );
}

// AC-1
#[test]
fn a_keyword_terms_and_a_range_hold_sketches_of_numbers_and_keywords() {
    let shard = shard("sketch-terms");
    // Every document has its own `n`, so each tag's count of distinct `n`
    // is its document count.
    let out = written(
        &shard,
        r#"{"size":0,"aggs":{"t":{"terms":{"field":"tag","size":3},"aggs":{
            "c":{"cardinality":{"field":"n"}}}}}}"#,
    );
    let counts: Vec<&str> = out
        .match_indices(r#""doc_count":"#)
        .map(|(i, _)| &out[i + 12..i + 14])
        .collect();
    let values: Vec<&str> = out
        .match_indices(r#""value":"#)
        .map(|(i, _)| &out[i + 8..i + 10])
        .collect();
    assert_eq!(counts.len(), 3, "{out}");
    assert_eq!(counts, values, "{out}");
    // A range holds the distinct tags of its documents: as many as a
    // `terms` of the same documents finds.
    let tags = written(
        &shard,
        r#"{"size":0,"query":{"range":{"n":{"lt":100}}},"aggs":{"t":{"terms":{"field":"tag","size":100}}}}"#,
    )
    .matches(r#""key":"#)
    .count();
    assert_eq!(
        written(
            &shard,
            r#"{"size":0,"aggs":{"r":{"range":{"field":"n","ranges":[{"to":100}]},"aggs":{
                "c":{"cardinality":{"field":"tag"}}}}}}"#
        ),
        format!(
            r#","aggregations":{{"r":{{"buckets":[{{"key":"*-100.0","to":100.0,"doc_count":100,"c":{{"value":{tags}}}}}]}}}}"#
        )
    );
}

// AC-2
#[test]
fn each_bucket_reserves_its_sketch() {
    use crate::aggs::bucket::{fixed_subs, keyed_subs};
    use crate::aggs::metric::hll;
    let shard = shard("sketch-reserved");
    let aggs = |body: &str| parse_chunks([body.as_bytes()]).expect("parses").aggs;
    let plain = aggs(
        r#"{"aggs":{"h":{"histogram":{"field":"n","interval":5},"aggs":{"m":{"min":{"field":"n"}}}}}}"#,
    );
    let sketched = aggs(
        r#"{"aggs":{"h":{"histogram":{"field":"n","interval":5},"aggs":{"m":{"cardinality":{"field":"n"}}}}}}"#,
    );
    // 53 buckets (keyed_subs_tests), each with a sketch at precision 14
    // and a reduce's registers.
    assert_eq!(
        keyed_subs::reserved(&shard, &sketched, QueryRanges::NONE)
            - keyed_subs::reserved(&shard, &plain, QueryRanges::NONE),
        53 * (hll::sketch_bytes(14) + (1 << 14))
    );
    let range = aggs(
        r#"{"aggs":{"r":{"range":{"field":"n","ranges":[{"to":1},{"from":1}]},"aggs":{"p":{"percentiles":{"field":"n","percents":[1,2]}}}}}}"#,
    );
    let range_plain = aggs(
        r#"{"aggs":{"r":{"range":{"field":"n","ranges":[{"to":1},{"from":1}]},"aggs":{"p":{"min":{"field":"n"}}}}}}"#,
    );
    assert_eq!(
        fixed_subs::reserved(&shard, &range, QueryRanges::NONE)
            - fixed_subs::reserved(&shard, &range_plain, QueryRanges::NONE),
        // Each range's digest at compression 100: the engine's 210 centroids
        // and 1,050 buffered slots, 16 bytes each, and the buffer's 4-byte
        // order, which the shard's value takes over; a reduce's digest of the
        // same sizes; and the two asked-for percents.
        2 * ((210 + 1050) * 16 * 2 + 1050 * 4 + 2 * 16)
    );
}

// AC-3
#[test]
fn a_composite_still_refuses_them() {
    let refused = parse_chunks([br#"{"aggs":{"c":{"composite":{"sources":[{"n":{"terms":{"field":"n"}}}]},"aggs":{"p":{"cardinality":{"field":"n"}}}}}}"#.as_slice()])
        .expect_err("refused")
        .into_failure();
    assert!(
        refused
            .reason
            .contains("a [cardinality] sub-aggregation of a [composite] aggregation"),
        "{}",
        refused.reason
    );
}

/// How many buckets the aggregation `name` of `body`'s answer has, in all
/// its parents: the `"key":` written at its depth.
fn bucket_count(shard: &OpenShard<Emulator>, body: &str) -> usize {
    written(shard, body).matches(r#""key":"#).count()
}

// AC-2: the bound is never below the buckets a search makes.
#[test]
fn the_span_bound_is_at_least_the_buckets_made() {
    use crate::aggs::bucket::keyed_subs;
    let shard = shard("sketch-bound");
    for agg in [
        r#""histogram":{"field":"n","interval":1}"#,
        r#""histogram":{"field":"n","interval":5}"#,
        r#""histogram":{"field":"n","interval":7,"offset":3}"#,
        r#""histogram":{"field":"n","interval":0.5}"#,
        r#""date_histogram":{"field":"n","fixed_interval":"7ms"}"#,
        r#""date_histogram":{"field":"n","fixed_interval":"7ms","offset":"3ms"}"#,
        r#""date_histogram":{"field":"n","calendar_interval":"second"}"#,
    ] {
        // The engine's buckets, which hold the sketches: those with a
        // document (the empty ones between are written with empty values).
        let agg = agg.replace("}", r#","min_doc_count":1}"#);
        let body = format!(r#"{{"size":0,"aggs":{{"h":{{{agg}}}}}}}"#);
        let made = bucket_count(&shard, &body);
        let aggs = parse_chunks([body.as_bytes()]).expect("parses").aggs;
        let bound = keyed_subs::span_buckets(&shard, &aggs[0], QueryRanges::NONE).expect("bounded");
        assert!(bound >= made, "{agg}: {bound} < {made}");
        assert!(
            keyed_subs::buckets(&shard, &aggs[0], QueryRanges::NONE) >= made,
            "{agg}"
        );
    }
    // A region zone rounds a fixed interval in local time: no span bound.
    let zoned = parse_chunks([br#"{"aggs":{"h":{"date_histogram":{"field":"n","fixed_interval":"7ms","time_zone":"America/New_York"}}}}"#.as_slice()])
        .expect("parses")
        .aggs;
    assert_eq!(
        keyed_subs::span_buckets(&shard, &zoned[0], QueryRanges::NONE),
        None
    );
}

// AC-2: a histogram under a histogram reserves for the buckets of every
// parent, at least the nested buckets the search makes.
#[test]
fn a_nested_histogram_reserves_for_every_parents_buckets() {
    use crate::aggs::bucket::keyed_subs;
    use crate::aggs::metric::hll;
    let shard = shard("sketch-nested");
    let body = r#"{"size":0,"aggs":{"o":{"histogram":{"field":"n","interval":1},"aggs":{
        "i":{"histogram":{"field":"n","interval":5},"aggs":{"c":{"cardinality":{"field":"n"}}}}}}}}"#;
    // Each of the 200 outer buckets holds one value, so one inner bucket:
    // 200 in all, though the inner span alone allows 53.
    let made = bucket_count(&shard, body) - 200;
    assert_eq!(made, 200);
    let aggs = parse_chunks([body.as_bytes()]).expect("parses").aggs;
    assert!(
        keyed_subs::reserved(&shard, &aggs, QueryRanges::NONE)
            >= made * (hll::sketch_bytes(14) + (1 << 14)),
        "{}",
        keyed_subs::reserved(&shard, &aggs, QueryRanges::NONE)
    );
}

// AC-2: a keyword `cardinality` under a bucket reserves its field's ordinals
// as one at the top level does.
#[test]
fn a_keyword_cardinality_under_a_bucket_reserves_its_ordinals() {
    use crate::aggs::metric::keyword_cardinality;
    let shard = shard("sketch-ords");
    let aggs = |body: &str| parse_chunks([body.as_bytes()]).expect("parses").aggs;
    let top = aggs(r#"{"aggs":{"c":{"cardinality":{"field":"tag"}}}}"#);
    let under = aggs(
        r#"{"aggs":{"h":{"histogram":{"field":"n","interval":50},"aggs":{"c":{"cardinality":{"field":"tag"}}}}}}"#,
    );
    let reserved = keyword_cardinality::reserved(&top, &shard);
    assert!(reserved > 0);
    assert_eq!(keyword_cardinality::reserved(&under, &shard), reserved);
}

// AC-1: a bucket that saw no document has the empty sketch.
#[test]
fn an_empty_bucket_answers_the_empty_sketch() {
    let shard = shard("sketch-empty");
    let out = written(
        &shard,
        r#"{"size":0,"aggs":{"h":{"histogram":{"field":"n","interval":100,"extended_bounds":{"min":0,"max":300}},"aggs":{
            "c":{"cardinality":{"field":"n"}},"p":{"percentiles":{"field":"n","percents":[50]}}}}}}"#,
    );
    assert!(
        // Written in the order Java's reduce leaves them (`hash_order`).
        out.contains(r#"{"key":300.0,"doc_count":0,"p":{"values":{"50.0":null}},"c":{"value":0}}"#),
        "{out}"
    );
}
