//! Sub-aggregations of a `terms` over a numeric field, run on a real index
//! of four segments and reduced across shards.
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

// ARITH: test sizes are small constants; an overflow panics the test, which
// fails it as it should.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::Arc;

use lucene_analysis::Analyzer;
use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{Emulator, PooledStore, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_testkit::index::{Spec, blobs};

use super::sub_values::BucketSubs;
use super::terms::{TermsOrder, TermsResult, TermsSpec, reduce};
use crate::aggs::metric::write_aggregations;
use crate::aggs::partial::{Format, Partial, Value};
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

fn terms(shard: &OpenShard<Emulator>, body: &str) -> TermsResult {
    match run(shard, body).expect("searches").remove(0).value {
        Value::Terms(t) => *t,
        other => panic!("not a terms: {other:?}"),
    }
}

// AC-1
#[test]
fn each_numeric_terms_bucket_holds_the_metrics_of_its_documents() {
    let shard = shard("terms-subs");
    // `n` is each document's own number 0 to 199, so every key has one document.
    let got = terms(
        &shard,
        r#"{"aggs":{"t":{"terms":{"field":"n","size":3,"order":{"_key":"asc"}},
            "aggs":{"lo":{"min":{"field":"n"}},"c":{"value_count":{"field":"n"}}}}}}"#,
    );
    assert_eq!(got.buckets, [(0, 1), (1, 1), (2, 1)]);
    let names: Vec<&str> = got.subs.meta.iter().map(|m| m.0.as_str()).collect();
    assert_eq!(names, ["lo", "c"]);
    let want = |k: f64| vec![Value::Min(k), Value::ValueCount(1)];
    assert_eq!(got.subs.lists, [want(0.0), want(1.0), want(2.0)]);
}

// AC-2
#[test]
fn a_keyword_terms_under_a_numeric_terms_counts_that_buckets_documents() {
    let shard = shard("terms-subs-kw");
    let got = terms(
        &shard,
        r#"{"query":{"range":{"n":{"gte":10,"lt":12}}},"aggs":{"t":{"terms":{"field":"n",
            "order":{"_key":"asc"}},"aggs":{"g":{"terms":{"field":"tag"}}}}}}"#,
    );
    let tags: Vec<Vec<(String, u64)>> = got
        .subs
        .lists
        .iter()
        .map(|list| match &list[0] {
            Value::KeywordTerms(t) => t.buckets.clone(),
            other => panic!("not a terms: {other:?}"),
        })
        .collect();
    // `tag` cycles over 16: document 10 holds t10, 11 holds t11.
    assert_eq!(tags, [[("t10".to_owned(), 1)], [("t11".to_owned(), 1)]]);
}

// AC-3
#[test]
fn a_numeric_terms_over_an_unmapped_field_has_no_bucket_and_the_empty_values() {
    let shard = shard("terms-subs-unmapped");
    let got = terms(
        &shard,
        r#"{"aggs":{"t":{"terms":{"field":"nope"},"aggs":{"c":{"value_count":{"field":"n"}}}}}}"#,
    );
    assert!(got.buckets.is_empty());
    assert!(got.subs.lists.is_empty());
    assert_eq!(got.subs.meta.len(), 1);
}

// AC-4
#[test]
fn a_numeric_terms_under_a_keyword_terms_under_a_range_is_refused() {
    let shard = shard("terms-subs-refused");
    let err = run(
        &shard,
        r#"{"aggs":{"o":{"range":{"field":"n","ranges":[{"to":100}]},"aggs":{"t":{"terms":{"field":"tag"},"aggs":{"u":{"terms":{"field":"n"}}}}}}}}"#,
    )
    .expect_err("refused");
    assert_eq!(err.status, 400);
    assert!(
        format!("{err:?}").contains("sub-aggregation of a keyword [terms]"),
        "{err:?}"
    );
}

// AC-5
fn part(buckets: &[(i64, u64, f64)], spec: &TermsSpec) -> Value {
    Value::Terms(Box::new(TermsResult {
        spec: spec.clone(),
        buckets: buckets.iter().map(|&(k, c, _)| (k, c)).collect(),
        subs: BucketSubs {
            meta: vec![("s".to_owned(), Format::Raw)],
            empty: vec![Value::Sum(0.0)],
            lists: buckets
                .iter()
                .map(|&(_, _, s)| vec![Value::Sum(s)])
                .collect(),
        },
        ..TermsResult::default()
    }))
}

#[test]
fn a_reduce_adds_each_keys_sub_aggregations_and_keeps_them_with_the_kept_buckets() {
    let spec = TermsSpec {
        size: 1,
        shard_size: 10,
        order: TermsOrder::CountDesc,
        ..TermsSpec::default()
    };
    // Key 2 totals 7 documents, key 1 five: only key 2 is kept, with the
    // sum of both shards' values for it.
    let one = part(&[(1, 5, 10.0), (2, 1, 20.0)], &spec);
    let two = part(&[(2, 6, 30.0)], &spec);
    let Some(Value::Terms(r)) = reduce(&[one, two]) else {
        panic!("no reduce");
    };
    assert_eq!(r.buckets, [(2, 7)]);
    assert_eq!(r.subs.lists, [vec![Value::Sum(50.0)]]);
    assert_eq!(r.other_doc_count, 5);
}

// AC-6
#[test]
fn a_buckets_sub_aggregations_follow_its_count_in_the_response() {
    let shard = shard("terms-subs-render");
    let parts = run(
        &shard,
        r#"{"query":{"range":{"n":{"gte":10,"lt":12}}},"aggs":{"t":{"terms":{"field":"n",
            "order":{"_key":"asc"}},"aggs":{"hi":{"max":{"field":"n"}}}}}}"#,
    )
    .expect("searches");
    let mut out = Vec::new();
    write_aggregations(&mut out, &parts).expect("writes");
    assert_eq!(
        String::from_utf8(out).expect("utf-8"),
        concat!(
            r#","aggregations":{"t":{"doc_count_error_upper_bound":0,"sum_other_doc_count":0,"buckets":["#,
            r#"{"key":10,"doc_count":1,"hi":{"value":10.0}},"#,
            r#"{"key":11,"doc_count":1,"hi":{"value":11.0}}]}}"#
        )
    );
}

// AC-7
#[test]
fn a_numeric_terms_reserves_for_the_fields_values_and_a_keyword_one_here_nothing() {
    use crate::aggs::bucket::keyed_subs;
    let shard = shard("terms-subs-reserved");
    let aggs = |body: &str| parse_chunks([body.as_bytes()]).expect("parses").aggs;
    let numeric =
        aggs(r#"{"aggs":{"t":{"terms":{"field":"n"},"aggs":{"m":{"min":{"field":"n"}}}}}}"#);
    let per_bucket = std::mem::size_of::<lucene_aggs::metric_aggs::MetricState>()
        + 3 * std::mem::size_of::<Value>();
    assert_eq!(
        keyed_subs::reserved(
            &shard,
            &numeric,
            crate::aggs::bucket::query_ranges::QueryRanges::NONE
        ),
        DOCS * per_bucket
    );
    // A keyword `terms` reserves in `keyword_subs`.
    let keyword =
        aggs(r#"{"aggs":{"t":{"terms":{"field":"tag"},"aggs":{"u":{"terms":{"field":"tag"}}}}}}"#);
    assert_eq!(
        keyed_subs::reserved(
            &shard,
            &keyword,
            crate::aggs::bucket::query_ranges::QueryRanges::NONE
        ),
        0
    );
}

fn keys_of(r: &TermsResult) -> Vec<(i64, u64)> {
    r.buckets.clone()
}

fn reduced(parts: Vec<TermsResult>) -> TermsResult {
    let values: Vec<Value> = parts
        .into_iter()
        .map(|p| Value::Terms(Box::new(p)))
        .collect();
    match reduce(&values).expect("reduces") {
        Value::Terms(t) => *t,
        other => panic!("not a terms: {other:?}"),
    }
}

// AC-9
#[test]
fn a_numeric_terms_orders_by_a_metric_sub_aggregation() {
    let shard = shard("terms-order-sub");
    let got = terms(
        &shard,
        r#"{"aggs":{"t":{"terms":{"field":"n","size":3,"order":{"hi":"desc"}},
            "aggs":{"hi":{"max":{"field":"n"}}}}}}"#,
    );
    // The shard keeps `shard_size` 14 of the 200 keys by the metric: 199 down to 186.
    assert_eq!(got.buckets.len(), 14);
    assert_eq!(got.buckets[0].0, 199);
    assert_eq!(got.other_doc_count, 186);
    assert_eq!(got.subs.lists[0], [Value::Max(199.0)]);
    assert_eq!(got.subs.lists[13], [Value::Max(186.0)]);
    let one = reduced(vec![got]);
    assert_eq!(keys_of(&one), [(199, 1), (198, 1), (197, 1)]);
    assert_eq!(one.subs.lists[2], [Value::Max(197.0)]);
    // Ascending, through the `value` key and through a stats key.
    for order in [r#"{"hi.value":"asc"}"#, r#"{"st.max":"asc"}"#] {
        let got = terms(
            &shard,
            &format!(
                r#"{{"aggs":{{"t":{{"terms":{{"field":"n","size":2,"order":{order}}},
                "aggs":{{"hi":{{"max":{{"field":"n"}}}},"st":{{"stats":{{"field":"n"}}}}}}}}}}}}"#
            ),
        );
        assert_eq!(got.buckets[0].0, 0, "{order}");
        assert_eq!(keys_of(&reduced(vec![got])), [(0, 1), (1, 1)], "{order}");
    }
}

// AC-9
#[test]
fn shard_results_ordered_by_a_sub_aggregation_reduce_by_the_reduced_value() {
    let shard = shard("terms-order-reduce");
    let part = |query: &str| {
        terms(
            &shard,
            &format!(
                r#"{{"query":{{"range":{{"n":{query}}}}},"aggs":{{"t":{{"terms":{{"field":"n","size":3,"order":{{"s":"desc"}}}},
                "aggs":{{"s":{{"sum":{{"field":"n"}}}}}}}}}}}}"#
            ),
        )
    };
    let low = part(r#"{"lt":100}"#);
    let high = part(r#"{"gte":100}"#);
    let both = reduced(vec![low, high]);
    assert_eq!(keys_of(&both), [(199, 1), (198, 1), (197, 1)]);
    assert_eq!(
        both.subs.lists,
        [
            [Value::Sum(199.0)],
            [Value::Sum(198.0)],
            [Value::Sum(197.0)]
        ]
    );
    // The documents of the buckets cut count as other.
    assert_eq!(both.other_doc_count, 197);
}

// AC-9
#[test]
fn equal_sub_aggregation_values_list_by_key_ascending() {
    let shard = shard("terms-order-ties");
    let got = terms(
        &shard,
        r#"{"aggs":{"t":{"terms":{"field":"n","size":3,"order":{"c":"desc"}},
            "aggs":{"c":{"value_count":{"field":"n"}}}}}}"#,
    );
    assert_eq!(keys_of(&reduced(vec![got])), [(0, 1), (1, 1), (2, 1)]);
}

// AC-9
#[test]
fn a_bad_order_path_on_a_numeric_terms_fails_as_opensearch_fails_it() {
    let shard = shard("terms-order-bad");
    let e = run(
        &shard,
        r#"{"aggs":{"t":{"terms":{"field":"n","order":{"nope":"asc"}},
            "aggs":{"hi":{"max":{"field":"n"}}}}}}"#,
    )
    .expect_err("fails");
    assert_eq!(e.status, 500);
    assert_eq!(e.failure.kind, "aggregation_execution_exception");
}
