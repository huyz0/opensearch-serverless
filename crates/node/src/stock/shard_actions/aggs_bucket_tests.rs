//! A query phase's bucket, sketch and geo aggregations: written by the
//! serverless forwarded answer and read back as stock results, in request
//! order beside the metrics built here.

use oss_reader::aggs::bucket::date_histogram::{DateHistogramResult, DateHistogramSpec};
use oss_reader::aggs::bucket::keyword_terms::KeywordTermsResult;
use oss_reader::aggs::bucket::sub_values::BucketSubs;
use oss_reader::aggs::bucket::terms::{TermsResult, TermsSpec};
use oss_reader::aggs::metric::hll::Hll;
use oss_reader::aggs::partial::{Format, Value};
use oss_stock_wire::aggs::{AggResult, InternalAggregations, Terms};
use oss_transport::actions::search_shard::aggs::{AggKind, AggRequest};
use oss_transport::actions::search_shard::{
    DateHistogramRequest, IntervalType, MultiRequest, Order, OrderSpec, RareRequest, TermsRequest,
};
use oss_transport::stream::Input;

use super::aggs_tests::{agg, asking, part};
use super::search_tests::{ILLEGAL_STATE, query, setup};
use super::tests::{ILLEGAL_ARGUMENT, kind, message};

fn options() -> TermsRequest {
    TermsRequest {
        size: 10,
        shard_size: -1,
        min_doc_count: 1,
        shard_min_doc_count: 0,
        order: OrderSpec {
            compound: false,
            items: vec![Order::CountDesc],
        },
        show_error: false,
    }
}

fn terms(name: &str) -> AggRequest {
    AggRequest {
        terms: Some(options()),
        ..agg(name, AggKind::Terms)
    }
}

fn histogram(name: &str) -> AggRequest {
    AggRequest {
        histogram: Some(DateHistogramRequest {
            order: OrderSpec {
                compound: false,
                items: vec![Order::KeyAsc],
            },
            keyed: false,
            min_doc_count: 1,
            interval: "1d".to_owned(),
            interval_type: IntervalType::Calendar,
            offset: 0,
        }),
        ..agg(name, AggKind::DateHistogram)
    }
}

fn answered(
    asked: Vec<AggRequest>,
    parts: Vec<oss_reader::aggs::partial::Partial>,
) -> InternalAggregations {
    let (stub, handlers, _) = setup(0);
    stub.answer_aggs(parts);
    let result = query(&handlers, &asking(asked)).expect("answered");
    let bytes = result.aggregations.expect("aggregations");
    InternalAggregations::read(&mut Input::new(&bytes)).unwrap()
}

#[test]
fn buckets_sketches_and_metrics_are_answered_as_stock_results_in_request_order() {
    let mut keyword = terms("tags");
    keyword.subs = vec![agg("top", AggKind::Max)];
    let asked = vec![
        agg("lo", AggKind::Min),
        keyword,
        terms("years"),
        histogram("days"),
        agg("u", AggKind::Cardinality),
    ];
    let mut day = DateHistogramSpec::default();
    day.rounding.kind = oss_reader::aggs::bucket::date_histogram::RoundingKind::Unit(
        oss_reader::aggs::bucket::date_histogram::DateUnit::Day,
    );
    let parts = vec![
        part("lo", Format::Raw, Value::Min(1.0)),
        part(
            "tags",
            Format::Raw,
            Value::KeywordTerms(Box::new(KeywordTermsResult {
                spec: TermsSpec::default(),
                other_doc_count: 2,
                doc_count_error: 0,
                buckets: vec![("a".to_owned(), 3), ("b".to_owned(), 1)],
                bucket_errors: Vec::new(),
                sub_meta: vec![("top".to_owned(), Format::Raw)],
                subs: vec![vec![Value::Max(9.0)], vec![Value::Max(4.0)]],
            })),
        ),
        part(
            "years",
            Format::Raw,
            Value::Terms(Box::new(TermsResult {
                spec: TermsSpec::default(),
                buckets: vec![(2024, 5)],
                subs: BucketSubs::default(),
                ..Default::default()
            })),
        ),
        part(
            "days",
            Format::Date,
            Value::DateHistogram(Box::new(DateHistogramResult {
                spec: day,
                buckets: vec![(86_400_000, 3), (172_800_000, 1)],
                subs: BucketSubs::default(),
            })),
        ),
        part(
            "u",
            Format::Raw,
            Value::Cardinality(Some(Hll::read(&[4, 0, 0]).expect("an empty sketch"))),
        ),
    ];
    let aggs = answered(asked, parts);
    let names: Vec<&str> = aggs.aggregations.iter().map(|a| a.name.as_str()).collect();
    assert_eq!(names, ["lo", "tags", "years", "days", "u"]);
    let AggResult::Terms(Terms::String(tags)) = &aggs.aggregations[1].result else {
        panic!("{:?}", aggs.aggregations[1]);
    };
    let keys: Vec<(&[u8], i64)> = tags
        .buckets
        .iter()
        .map(|b| (b.key.as_slice(), b.doc_count))
        .collect();
    assert_eq!(keys, [(&b"a"[..], 3), (&b"b"[..], 1)]);
    assert_eq!(tags.other_doc_count, 2);
    let sub = &tags.buckets[0].aggregations.aggregations[0];
    assert_eq!(sub.name, "top", "a bucket carries its sub-aggregation");
    assert!(matches!(&sub.result, AggResult::Max(m) if m.value == 9.0));
    let AggResult::Terms(Terms::Long(years)) = &aggs.aggregations[2].result else {
        panic!("{:?}", aggs.aggregations[2]);
    };
    assert_eq!(
        (years.buckets[0].key, years.buckets[0].doc_count),
        (2024, 5)
    );
    let AggResult::DateHistogram(days) = &aggs.aggregations[3].result else {
        panic!("{:?}", aggs.aggregations[3]);
    };
    let buckets: Vec<(i64, i64)> = days.buckets.iter().map(|b| (b.key, b.doc_count)).collect();
    assert_eq!(buckets, [(86_400_000, 3), (172_800_000, 1)]);
    assert!(matches!(
        &aggs.aggregations[4].result,
        AggResult::Cardinality(_)
    ));
}

#[test]
fn a_bucket_result_the_forwarded_answer_refuses_fails_the_shard() {
    let (stub, handlers, _) = setup(0);
    stub.answer_aggs(vec![part(
        "years",
        Format::Boolean,
        Value::Terms(Box::default()),
    )]);
    let e = query(&handlers, &asking(vec![terms("years")])).expect_err("a boolean bucket");
    assert!(message(&e).contains("boolean"), "{e:?}");
}

#[test]
fn a_bucket_result_of_another_kind_fails_the_shard() {
    let (stub, handlers, _) = setup(0);
    stub.answer_aggs(vec![part("years", Format::Raw, Value::Max(1.0))]);
    let e = query(&handlers, &asking(vec![terms("years")])).expect_err("not terms");
    assert!(message(&e).contains("[years]"), "named: {e:?}");
}

fn keyword(name: &str, buckets: &[(&str, u64)], subs: Vec<Vec<Value>>) -> Value {
    let sub_meta = if subs.is_empty() {
        Vec::new()
    } else {
        vec![(name.to_owned(), Format::Raw)]
    };
    Value::KeywordTerms(Box::new(KeywordTermsResult {
        spec: TermsSpec::default(),
        other_doc_count: 0,
        doc_count_error: 0,
        buckets: buckets.iter().map(|(k, n)| ((*k).to_owned(), *n)).collect(),
        bucket_errors: Vec::new(),
        sub_meta,
        subs,
    }))
}

#[test]
fn rare_and_multi_terms_are_refused_by_name_at_any_depth_before_the_reader() {
    let (stub, handlers, _) = setup(0);
    let rare = AggRequest {
        rare: Some(RareRequest { max_doc_count: 1 }),
        ..agg("few", AggKind::RareTerms)
    };
    let multi = AggRequest {
        multi: Some(MultiRequest {
            fields: vec!["a".to_owned(), "b".to_owned()],
            options: options(),
        }),
        ..agg("pairs", AggKind::MultiTerms)
    };
    for (asked, named) in [
        (
            vec![agg("lo", AggKind::Min), rare.clone()],
            "rare_terms aggregation [few]",
        ),
        (vec![multi.clone()], "multi_terms aggregation [pairs]"),
        (
            vec![AggRequest {
                subs: vec![rare],
                ..terms("tags")
            }],
            "rare_terms aggregation [few]",
        ),
        (
            vec![AggRequest {
                subs: vec![multi],
                ..histogram("days")
            }],
            "multi_terms aggregation [pairs]",
        ),
    ] {
        let e = query(&handlers, &asking(asked)).expect_err("refused");
        assert_eq!(kind(&e), Some(ILLEGAL_ARGUMENT), "{named}");
        assert!(message(&e).contains(named), "{named}: {e:?}");
    }
    assert!(stub.searches().is_empty(), "the engine was never asked");
}

#[test]
fn terms_over_an_ip_field_fail_the_shard_rather_than_answer_hex_keys() {
    let (stub, handlers, _) = setup(0);
    let mut spec = TermsSpec::default();
    spec.keyword.ip_keys = true;
    stub.answer_aggs(vec![part(
        "hosts",
        Format::Raw,
        Value::KeywordTerms(Box::new(KeywordTermsResult {
            spec,
            other_doc_count: 0,
            doc_count_error: 0,
            buckets: vec![("0000000000000000000000000a000001".to_owned(), 1)],
            bucket_errors: Vec::new(),
            sub_meta: Vec::new(),
            subs: Vec::new(),
        })),
    )]);
    let e = query(&handlers, &asking(vec![terms("hosts")])).expect_err("an ip field");
    assert!(message(&e).contains("ip field"), "{e:?}");
}

#[test]
fn a_sub_aggregation_the_request_did_not_ask_for_fails_the_shard() {
    let mut asked = terms("tags");
    asked.subs = vec![agg("top", AggKind::Max)];
    // The reader names the sub-aggregation otherwise, answers it with
    // another kind, or answers a second one.
    let renamed = Value::KeywordTerms(Box::new(KeywordTermsResult {
        sub_meta: vec![("other".to_owned(), Format::Raw)],
        ..*match keyword("top", &[("a", 1)], vec![vec![Value::Max(1.0)]]) {
            Value::KeywordTerms(k) => k,
            _ => unreachable!(),
        }
    }));
    let other_kind = keyword("top", &[("a", 1)], vec![vec![Value::Min(1.0)]]);
    let extra = Value::KeywordTerms(Box::new(KeywordTermsResult {
        sub_meta: vec![
            ("top".to_owned(), Format::Raw),
            ("x".to_owned(), Format::Raw),
        ],
        subs: vec![vec![Value::Max(1.0), Value::Max(2.0)]],
        ..*match keyword("top", &[("a", 1)], vec![vec![Value::Max(1.0)]]) {
            Value::KeywordTerms(k) => k,
            _ => unreachable!(),
        }
    }));
    for (what, value, named) in [
        ("renamed", renamed, "[top]"),
        ("min", other_kind, "[top]"),
        ("extra", extra, "[tags]"),
    ] {
        let (stub, handlers, _) = setup(0);
        stub.answer_aggs(vec![part("tags", Format::Raw, value)]);
        let e = query(&handlers, &asking(vec![asked.clone()])).expect_err(what);
        assert_eq!(kind(&e), Some(ILLEGAL_STATE), "{what}");
        assert!(message(&e).contains(named), "{what}: {e:?}");
    }
}

#[test]
fn an_empty_terms_is_answered_as_unmapped_at_every_depth() {
    let mut outer = terms("tags");
    outer.subs = vec![terms("inner")];
    let aggs = answered(
        vec![outer, terms("years")],
        vec![
            part(
                "tags",
                Format::Raw,
                Value::KeywordTerms(Box::new(KeywordTermsResult {
                    spec: TermsSpec::default(),
                    other_doc_count: 0,
                    doc_count_error: 0,
                    buckets: vec![("a".to_owned(), 2)],
                    bucket_errors: Vec::new(),
                    sub_meta: vec![("inner".to_owned(), Format::Raw)],
                    subs: vec![vec![Value::Terms(Box::default())]],
                })),
            ),
            part("years", Format::Raw, Value::Terms(Box::default())),
        ],
    );
    let AggResult::Terms(Terms::String(tags)) = &aggs.aggregations[0].result else {
        panic!("{:?}", aggs.aggregations[0]);
    };
    let inner = &tags.buckets[0].aggregations.aggregations[0];
    assert_eq!(inner.result.writeable_name(), "umterms", "{inner:?}");
    assert_eq!(aggs.aggregations[1].result.writeable_name(), "umterms");
}
