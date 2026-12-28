//! A `terms` over a script with string keys, answered as a keyword `terms`.
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use std::sync::Arc;

use lucene_aggs::bucket_aggs::TermsOrder;

use super::convert;
use crate::aggs::bucket::composite::{CompositeResult, CompositeSpec};
use crate::aggs::bucket::script_keys::ScriptKeys;
use crate::aggs::bucket::sub_values::BucketSubs;
use crate::aggs::bucket::terms::{TermsResult, TermsSpec};
use crate::aggs::bucket::{
    date_histogram::DateHistogramResult, filters::FiltersResult, histogram::HistogramResult,
    keyword_terms::KeywordTermsResult, range::RangeResult,
};
use crate::aggs::metric::{Metric, MetricAgg};
use crate::aggs::partial::{Format, Partial, Value};

/// Keys `b`, `a`, `c`, by ids 0, 1, 2.
fn keys() -> Arc<ScriptKeys> {
    let keys = Arc::new(ScriptKeys::default());
    for key in ["b", "a", "c"] {
        keys.id(key.to_owned()).expect("an id");
    }
    keys
}

fn script_terms(name: &str, keys: &Arc<ScriptKeys>, spec: TermsSpec) -> MetricAgg {
    let mut agg = MetricAgg::new(name, Metric::Terms, "");
    agg.terms = Some(Box::new(spec));
    agg.script_keys = Some(Arc::clone(keys));
    agg
}

/// The engine's answer by id: `b` 1, `a` 3, `c` 2.
fn by_id(spec: TermsSpec) -> Value {
    Value::Terms(Box::new(TermsResult {
        spec,
        buckets: vec![(0, 1), (1, 3), (2, 2)],
        ..TermsResult::default()
    }))
}

fn keyword(value: &Value) -> &KeywordTermsResult {
    match value {
        Value::KeywordTerms(k) => k,
        other => panic!("not a keyword terms: {other:?}"),
    }
}

fn run(spec: TermsSpec) -> KeywordTermsResult {
    let keys = keys();
    let aggs = [script_terms("t", &keys, spec.clone())];
    let mut parts = [Partial {
        name: "t".to_owned(),
        format: Format::Double,
        value: by_id(spec),
    }];
    convert(&aggs, &mut parts).expect("converts");
    assert_eq!(parts[0].format, Format::Raw);
    keyword(&parts[0].value).clone()
}

fn spec(order: TermsOrder, shard_size: usize) -> TermsSpec {
    TermsSpec {
        order,
        shard_size,
        ..TermsSpec::default()
    }
}

#[test]
fn a_shard_keeps_its_best_keys_by_the_order_and_sends_them_by_key() {
    for (order, want, other) in [
        (TermsOrder::CountDesc, vec![("a", 3), ("c", 2)], 1),
        (TermsOrder::CountAsc, vec![("b", 1), ("c", 2)], 3),
        (TermsOrder::KeyAsc, vec![("a", 3), ("b", 1)], 2),
        (TermsOrder::KeyDesc, vec![("c", 2), ("b", 1)], 3),
    ] {
        let made = run(spec(order, 2));
        let got: Vec<(&str, u64)> = made.buckets.iter().map(|(k, c)| (k.as_str(), *c)).collect();
        assert_eq!(got, want, "{order:?}");
        assert_eq!(made.other_doc_count, other, "{order:?}");
        assert!(made.subs.is_empty(), "{order:?}");
    }
}

#[test]
fn a_key_the_shard_never_gave_fails_it() {
    let keys = Arc::new(ScriptKeys::default());
    let aggs = [script_terms("t", &keys, TermsSpec::default())];
    let mut parts = [Partial {
        name: "t".to_owned(),
        format: Format::Double,
        value: by_id(TermsSpec::default()),
    }];
    let e = convert(&aggs, &mut parts).expect_err("lost");
    assert_eq!(e.status, 500);
}

#[test]
fn a_request_without_such_a_terms_is_left_alone() {
    let aggs = [MetricAgg::new("t", Metric::Terms, "n")];
    let value = by_id(TermsSpec::default());
    let mut parts = [Partial {
        name: "t".to_owned(),
        format: Format::Double,
        value: value.clone(),
    }];
    convert(&aggs, &mut parts).expect("converts");
    assert_eq!(parts[0].value, value);
}

fn meta() -> Vec<(String, Format)> {
    vec![
        ("other".to_owned(), Format::Raw),
        ("t".to_owned(), Format::Double),
    ]
}

fn subs(inner: &Value) -> BucketSubs {
    BucketSubs {
        meta: meta(),
        empty: vec![Value::ValueCount(0), by_id(TermsSpec::default())],
        lists: vec![vec![Value::ValueCount(0), inner.clone()]],
    }
}

/// One of each bucket value, every one holding `inner` under the name `t`.
fn holders(inner: &Value) -> Vec<Value> {
    let rows = || vec![vec![Value::ValueCount(0), inner.clone()]];
    vec![
        Value::Terms(Box::new(TermsResult {
            subs: subs(inner),
            ..TermsResult::default()
        })),
        Value::Composite(Box::new(CompositeResult {
            spec: CompositeSpec {
                sources: Vec::new(),
                size: 10,
                after: None,
            },
            buckets: Vec::new(),
            subs: subs(inner),
        })),
        Value::Histogram(Box::new(HistogramResult {
            subs: subs(inner),
            ..HistogramResult::default()
        })),
        Value::DateHistogram(Box::new(DateHistogramResult {
            subs: subs(inner),
            ..DateHistogramResult::default()
        })),
        Value::KeywordTerms(Box::new(KeywordTermsResult {
            sub_meta: meta(),
            subs: rows(),
            ..run(TermsSpec::default())
        })),
        Value::Range(Box::new(RangeResult {
            sub_meta: meta(),
            subs: rows(),
            ..RangeResult::default()
        })),
        Value::Filters(Box::new(FiltersResult {
            sub_meta: meta(),
            subs: rows(),
            ..FiltersResult::default()
        })),
    ]
}

/// The sub-aggregation values of `value`'s buckets, and the values a reduce fills in.
fn inner_values(value: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    let mut take = |meta: &[(String, Format)], lists: &[Vec<Value>], empty: &[Value]| {
        assert_eq!(meta[1].1, Format::Raw);
        out.extend(lists.iter().map(|l| l[1].clone()));
        out.extend(empty.get(1).cloned());
    };
    match value {
        Value::Terms(r) => take(&r.subs.meta, &r.subs.lists, &r.subs.empty),
        Value::Composite(r) => take(&r.subs.meta, &r.subs.lists, &r.subs.empty),
        Value::Histogram(r) => take(&r.subs.meta, &r.subs.lists, &r.subs.empty),
        Value::DateHistogram(r) => take(&r.subs.meta, &r.subs.lists, &r.subs.empty),
        Value::KeywordTerms(r) => take(&r.sub_meta, &r.subs, &[]),
        Value::Range(r) => take(&r.sub_meta, &r.subs, &[]),
        Value::Filters(r) => take(&r.sub_meta, &r.subs, &[]),
        other => panic!("no buckets: {other:?}"),
    }
    out
}

#[test]
fn such_a_terms_under_every_kind_of_bucket_is_converted() {
    let keys = keys();
    let mut parent = MetricAgg::new("p", Metric::Filter, "");
    parent.subs = vec![
        MetricAgg::new("other", Metric::ValueCount, "n"),
        script_terms("t", &keys, TermsSpec::default()),
    ];
    let aggs = [parent];
    for holder in holders(&by_id(TermsSpec::default())) {
        let mut parts = [Partial {
            name: "p".to_owned(),
            format: Format::Raw,
            value: holder,
        }];
        convert(&aggs, &mut parts).expect("converts");
        let inner = inner_values(&parts[0].value);
        assert!(!inner.is_empty());
        for v in &inner {
            let made = keyword(v);
            assert_eq!(made.buckets[0], ("a".to_owned(), 3), "{:?}", parts[0].value);
        }
    }
    // A value of a kind without buckets is left alone.
    let mut parts = [Partial {
        name: "p".to_owned(),
        format: Format::Raw,
        value: Value::ValueCount(1),
    }];
    convert(&aggs, &mut parts).expect("converts");
    assert_eq!(parts[0].value, Value::ValueCount(1));
}
