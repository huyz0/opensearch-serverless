//! Bucket sub-aggregations of a top-level keyword `terms`, served in two
//! passes, run on the index of four segments.
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

// ARITH: test sizes are small constants; an overflow panics the test, which
// fails it as it should.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::Arc;

use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{BlobStore, Emulator, PooledStore, Rounds, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_testkit::index::{Spec, TAGS, blobs};

use super::super::keyword_collect_tests::{keys, run, shard, terms};
use crate::aggs::bucket::keyword_terms::KeywordTermsResult;
use crate::aggs::partial::Value;
use crate::prefetch::OpenPrefetch;
use crate::shard_files::ShardFiles;
use crate::{OpenShard, open_located_with, open_shard};

const DOCS: usize = 200;

/// Each kept bucket's histogram as `(key, doc count)` pairs.
fn histograms(r: &KeywordTermsResult) -> Vec<Vec<(f64, u64)>> {
    r.subs
        .iter()
        .map(|list| match &list[0] {
            Value::Histogram(h) => h.buckets.clone(),
            other => panic!("not a histogram: {other:?}"),
        })
        .collect()
}

/// The histogram of `n` at `interval` over the documents of `term`, from
/// the index's own rule: document `i` has `tag` `t<i % 16>` and `n` `i`.
fn oracle(term: &str, interval: usize, docs: impl Iterator<Item = usize>) -> Vec<(f64, u64)> {
    let tag: usize = term[1..].parse().expect("a tag");
    let mut out: Vec<(f64, u64)> = Vec::new();
    for i in docs.filter(|i| i % TAGS == tag) {
        let key = (i / interval * interval) as f64;
        match out.last_mut() {
            Some((k, c)) if *k == key => *c += 1,
            _ => out.push((key, 1)),
        }
    }
    out
}

fn body(terms: &str, subs: &str) -> String {
    format!(
        r#"{{"size":0,"aggs":{{"t":{{"terms":{{"field":"tag",{terms}}},"aggs":{{{subs}}}}}}}}}"#
    )
}

const HISTOGRAM: &str = r#""h":{"histogram":{"field":"n","interval":50}}"#;

// AC-1
#[test]
fn a_histogram_under_a_keyword_terms_counts_each_kept_terms_documents() {
    let shard = shard("two-pass-h", DOCS);
    // `shard_size` 13 of the 16 tags: two passes.
    let got = terms(&shard, &body(r#""size":2"#, HISTOGRAM));
    let plain = terms(
        &shard,
        &body(r#""size":2"#, r#""c":{"value_count":{"field":"n"}}"#),
    );
    assert_eq!(keys(&got), keys(&plain));
    assert_eq!(got.buckets.len(), 13);
    assert_eq!(got.other_doc_count, plain.other_doc_count);
    assert!(got.other_doc_count > 0);
    assert_eq!(got.doc_count_error, plain.doc_count_error);
    for ((term, _), histogram) in got.buckets.iter().zip(histograms(&got)) {
        assert_eq!(histogram, oracle(term, 50, 0..DOCS), "{term}");
    }
}

// AC-2
#[test]
fn a_field_with_no_more_terms_than_the_shard_size_gives_the_same_buckets_in_one_pass() {
    let shard = shard("two-pass-one", DOCS);
    let one = terms(&shard, &body(r#""size":2,"shard_size":16"#, HISTOGRAM));
    let two = terms(&shard, &body(r#""size":2,"shard_size":15"#, HISTOGRAM));
    assert_eq!(one.buckets.len(), TAGS);
    assert_eq!(two.buckets.len(), 15);
    let one_kept: Vec<_> = one.buckets.iter().zip(histograms(&one)).take(15).collect();
    let two_kept: Vec<_> = two.buckets.iter().zip(histograms(&two)).collect();
    assert_eq!(one_kept, two_kept);
}

// AC-1
#[test]
fn a_range_filters_and_numeric_terms_under_a_keyword_terms_are_each_terms() {
    let shard = shard("two-pass-kinds", DOCS);
    let got = terms(
        &shard,
        &body(
            r#""size":1,"include":["t3","t4","t5","t6","t7","t8","t9","t10","t11","t12","t13","t14","t15","t0"]"#,
            r#""r":{"range":{"field":"n","ranges":[{"to":100},{"from":100}]}},
            "f":{"filters":{"filters":{"low":{"range":{"n":{"lt":50}}}}}},
            "u":{"terms":{"field":"n","size":2,"order":{"_key":"asc"}}}"#,
        ),
    );
    // 14 included terms over a `shard_size` of 11: two passes.
    assert_eq!(got.buckets.len(), 11);
    for ((term, count), list) in got.buckets.iter().zip(&got.subs) {
        let tag: usize = term[1..].parse().expect("a tag");
        let low = (0..100).filter(|i| i % TAGS == tag).count() as u64;
        match &list[0] {
            Value::Range(r) => {
                let counts: Vec<u64> = r.buckets.iter().map(|b| b.doc_count).collect();
                assert_eq!(counts, [low, count - low], "{term}");
            }
            other => panic!("not a range: {other:?}"),
        }
        match &list[1] {
            Value::Filters(f) => assert_eq!(
                f.buckets.iter().map(|b| b.1).collect::<Vec<u64>>(),
                [(0..50).filter(|i| i % TAGS == tag).count() as u64],
                "{term}"
            ),
            other => panic!("not a filters: {other:?}"),
        }
        match &list[2] {
            Value::Terms(t) => {
                assert_eq!(t.buckets, [(tag as i64, 1), ((tag + TAGS) as i64, 1)]);
            }
            other => panic!("not a numeric terms: {other:?}"),
        }
    }
}

// AC-3
#[test]
fn an_order_by_a_metric_keeps_the_best_terms_and_their_histograms() {
    let shard = shard("two-pass-order", DOCS);
    let got = terms(
        &shard,
        &body(
            r#""size":2,"order":{"s":"asc"}"#,
            &format!(r#""s":{{"sum":{{"field":"n"}}}},{HISTOGRAM}"#),
        ),
    );
    let plain = terms(
        &shard,
        &body(
            r#""size":2,"order":{"s":"asc"}"#,
            r#""s":{"sum":{"field":"n"}}"#,
        ),
    );
    assert_eq!(keys(&got), keys(&plain));
    assert_eq!(got.other_doc_count, plain.other_doc_count);
    let sums: Vec<&Value> = got.subs.iter().map(|l| &l[0]).collect();
    let plain_sums: Vec<&Value> = plain.subs.iter().map(|l| &l[0]).collect();
    assert_eq!(sums, plain_sums);
    for (term, list) in got.buckets.iter().zip(&got.subs) {
        match &list[1] {
            Value::Histogram(h) => assert_eq!(h.buckets, oracle(&term.0, 50, 0..DOCS)),
            other => panic!("not a histogram: {other:?}"),
        }
    }
}

// AC-4
#[test]
fn include_missing_and_zero_count_terms_keep_their_buckets_and_counts() {
    let shard = shard("two-pass-zero", DOCS);
    // `n < 10`: `t0` and `t2` to `t9` hold one document each, `t10` to `t15`
    // none, and the `missing` term `a0`, which sorts before every tag and so
    // moves every ordinal up one, none. 16 candidates over a `shard_size` of
    // 12: two passes, keeping the nine ones, then `a0`, `t10` and `t11`.
    let query = r#""query":{"range":{"n":{"lt":10}}},"#;
    let terms_part =
        r#""size":1,"shard_size":12,"min_doc_count":0,"exclude":["t1"],"missing":"a0""#;
    let full = body(terms_part, HISTOGRAM).replacen('{', &format!("{{{query}"), 1);
    let plain = body(terms_part, r#""c":{"value_count":{"field":"n"}}"#).replacen(
        '{',
        &format!("{{{query}"),
        1,
    );
    let got = terms(&shard, &full);
    let plain = terms(&shard, &plain);
    assert_eq!(keys(&got), keys(&plain));
    assert_eq!(got.other_doc_count, plain.other_doc_count);
    let ones = ["t0", "t2", "t3", "t4", "t5", "t6", "t7", "t8", "t9"].map(|t| (t, 1));
    let zeros = ["a0", "t10", "t11"].map(|t| (t, 0));
    // A shard lists its kept buckets by term.
    let mut kept = [&ones[..], &zeros[..]].concat();
    kept.sort();
    assert_eq!(keys(&got), kept);
    for ((term, count), histogram) in got.buckets.iter().zip(histograms(&got)) {
        if *count == 0 {
            assert!(histogram.is_empty(), "{term}");
        } else {
            assert_eq!(histogram, oracle(term, 50, 0..10), "{term}");
        }
    }
}

// AC-5
#[test]
fn a_bucket_aggregation_under_a_nested_keyword_terms_is_still_refused() {
    let shard = shard("two-pass-deep", DOCS);
    for request in [
        r#"{"aggs":{"o":{"range":{"field":"n","ranges":[{"to":5}]},"aggs":{"t":{"terms":{"field":"tag"},"aggs":{"h":{"histogram":{"field":"n","interval":5}}}}}}}}"#,
        r#"{"aggs":{"t":{"terms":{"field":"tag"},"aggs":{"k":{"terms":{"field":"k0"},"aggs":{"h":{"histogram":{"field":"n","interval":5}}}}}}}}"#,
    ] {
        let err = run(&shard, request).expect_err("refused");
        assert!(
            format!("{err:?}").contains("[histogram] sub-aggregation of a keyword [terms]"),
            "{err:?}"
        );
    }
}

// AC-5
#[test]
fn an_order_through_a_bucket_sub_aggregation_is_still_refused() {
    let shard = shard("two-pass-through", DOCS);
    let err = run(
        &shard,
        &body(
            r#""size":2,"order":{"f":"desc"}"#,
            r#""f":{"filter":{"range":{"n":{"lt":50}}}}"#,
        ),
    )
    .expect_err("refused");
    assert!(
        format!("{err:?}").contains("sub-aggregation of a keyword [terms]"),
        "{err:?}"
    );
}

/// A shard of `docs` documents in one segment, with room for its buckets.
fn big_shard(name: &str, docs: usize) -> OpenShard<Emulator> {
    let config = BudgetConfig::new(512 << 20)
        .with_pool(Pool::Transport, 512 << 20)
        .expect("fits");
    let budget = MemoryBudget::new(&config);
    let buffers = BufferPool::new(&budget, Pool::Transport, SMALL_BUFFER, 8).expect("fits");
    let store = PooledStore::new(Emulator::new(256 << 20, 1), buffers);
    for (key, bytes) in blobs("", &Spec::new(name, docs).segments_of(docs)) {
        store.put(&key, &mut SliceSource::new(&bytes)).expect("put");
    }
    let cache = Arc::new(PageCache::new(PageCacheConfig::default()).expect("page cache"));
    open_shard(Arc::new(store), cache, "", name, 0).expect("opens")
}

// AC-6
#[test]
fn the_bucket_limit_counts_the_kept_terms_buckets_not_every_terms() {
    // 70,000 documents: one pass would hold 16 tags x 4,375 values = 70,000
    // keys, past the limit of 65,535; two passes hold 13 x 4,375 = 56,875.
    let docs = 70_000;
    let shard = big_shard("two-pass-limit", docs);
    let histogram = r#""h":{"histogram":{"field":"n","interval":1}}"#;
    let got = terms(&shard, &body(r#""size":2"#, histogram));
    assert_eq!(got.buckets.len(), 13);
    let total: usize = histograms(&got).iter().map(Vec::len).sum();
    assert_eq!(total, 13 * docs / TAGS);
    // Every term kept: one pass, and the limit refuses it as stock would.
    let err =
        run(&shard, &body(r#""size":2,"shard_size":16"#, histogram)).expect_err("past the limit");
    assert_eq!(err.status, 503);
    assert!(
        format!("{err:?}").contains("too_many_buckets_exception"),
        "{err:?}"
    );
}

/// The requests opening a cold shard with no prefetch and searching `body`
/// make: each file is fetched when first opened, and held while the shard is.
fn cold_search_requests(name: &str, body: &str) -> u64 {
    let config = BudgetConfig::new(4 << 20)
        .with_pool(Pool::Transport, 4 << 20)
        .expect("fits");
    let budget = MemoryBudget::new(&config);
    let buffers = BufferPool::new(&budget, Pool::Transport, SMALL_BUFFER, 32).expect("fits");
    let store = Arc::new(PooledStore::new(
        Rounds::new(Emulator::new(64 << 20, 1)),
        buffers,
    ));
    let spec = Spec::new(name, DOCS)
        .segments_of(50)
        .with_texts(1)
        .with_keywords(1);
    for (key, bytes) in blobs("", &spec) {
        store.put(&key, &mut SliceSource::new(&bytes)).expect("put");
    }
    let before = store.store().meter().total();
    let (files, meta) = ShardFiles::open_with_meta(&store, "", name, 0).expect("locates");
    let cache = Arc::new(PageCache::new(PageCacheConfig::default()).expect("page cache"));
    let shard = open_located_with(
        store.clone(),
        cache,
        "",
        name,
        0,
        files,
        meta,
        &OpenPrefetch::off(),
    )
    .expect("opens");
    let source = crate::dsl::parse_chunks([body.as_bytes()]).expect("parses");
    crate::search::search(
        &shard,
        "idx",
        &source,
        &lucene_analysis::Analyzer::standard(None),
    )
    .expect("searches");
    store.store().meter().total() - before
}

// AC-7
#[test]
fn the_second_pass_makes_no_request() {
    let one = body(r#""size":2,"shard_size":16"#, HISTOGRAM);
    let two = body(r#""size":2,"shard_size":15"#, HISTOGRAM);
    let one = cold_search_requests("two-pass-cost-1", &one);
    let two = cold_search_requests("two-pass-cost-2", &two);
    assert!(one > 0);
    assert_eq!(two, one);
}

// AC-8
#[test]
fn the_reservation_holds_the_second_pass_and_its_buckets() {
    use crate::aggs::bucket::keyword_collect::Parent;
    use crate::aggs::bucket::keyword_subs::reserved;
    use crate::aggs::bucket::query_ranges::QueryRanges;
    let shard = shard("two-pass-reserve", DOCS);
    let source =
        crate::dsl::parse_chunks([body(r#""size":2"#, HISTOGRAM).as_bytes()]).expect("parses");
    let agg = &source.aggs[0];
    let mut scalar = agg.clone();
    scalar.subs.clear();
    let with = reserved(&shard, agg, Parent::TOP, QueryRanges::NONE);
    let without = reserved(&shard, &scalar, Parent::TOP, QueryRanges::NONE);
    // The terms counted twice, and 13 kept terms' histograms of 4 buckets.
    let under =
        crate::aggs::bucket::nested_subs::reserved(&shard, &agg.subs[0], 13, 13, QueryRanges::NONE);
    assert!(under > 0);
    assert_eq!(with, without * 2 + under);
}
