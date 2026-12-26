//! A query phase's numeric `histogram`: the reader's result answered as the
//! stock `InternalHistogram` a Java shard writes, with its empty-bucket
//! info and each bucket's sub-aggregations.

use oss_reader::aggs::bucket::histogram::{HistogramResult, HistogramSpec};
use oss_reader::aggs::bucket::sub_values::BucketSubs;
use oss_reader::aggs::partial::{Format, Value};
use oss_stock_wire::DocValueFormat;
use oss_stock_wire::aggs::{AggResult, InternalAggregations};
use oss_transport::actions::search_shard::aggs::{AggKind, AggRequest};
use oss_transport::actions::search_shard::{HistogramRequest, Order, OrderSpec};
use oss_transport::stream::Input;

use super::aggs_tests::{agg, asking, part};
use super::search_tests::{query, setup};
use super::tests::message;

fn options(min_doc_count: i64) -> HistogramRequest {
    HistogramRequest {
        order: OrderSpec {
            compound: false,
            items: vec![Order::KeyAsc],
        },
        keyed: false,
        min_doc_count,
        interval: 10.0,
        offset: 0.0,
        extended_bounds: None,
        hard_bounds: None,
    }
}

fn histogram(name: &str, min_doc_count: i64) -> AggRequest {
    AggRequest {
        numeric_histogram: Some(options(min_doc_count)),
        ..agg(name, AggKind::Histogram)
    }
}

fn result(buckets: Vec<(f64, u64)>, subs: BucketSubs) -> Value {
    Value::Histogram(Box::new(HistogramResult {
        spec: HistogramSpec {
            interval: 10.0,
            ..HistogramSpec::default()
        },
        buckets,
        subs,
    }))
}

fn answered(asked: Vec<AggRequest>, parts: Vec<oss_reader::aggs::partial::Partial>) -> AggResult {
    let (stub, handlers, _) = setup(0);
    stub.answer_aggs(parts);
    let result = query(&handlers, &asking(asked)).expect("answered");
    let bytes = result.aggregations.expect("aggregations");
    let mut aggs = InternalAggregations::read(&mut Input::new(&bytes)).unwrap();
    assert_eq!(aggs.aggregations.len(), 1);
    aggs.aggregations.remove(0).result
}

#[test]
fn a_histogram_is_answered_as_internal_histogram_with_its_empty_bucket_info() {
    let mut asked = histogram("h", 0);
    asked.subs = vec![agg("m", AggKind::Max)];
    if let Some(o) = asked.numeric_histogram.as_mut() {
        o.extended_bounds = Some((Some(-10.0), None));
    }
    let subs = BucketSubs {
        meta: vec![("m".to_owned(), Format::Raw)],
        empty: vec![Value::Max(f64::NEG_INFINITY)],
        lists: vec![vec![Value::Max(4.0)], vec![Value::Max(25.0)]],
    };
    let got = answered(
        vec![asked],
        vec![part(
            "h",
            Format::Raw,
            result(vec![(0.0, 3), (20.0, 1)], subs),
        )],
    );
    let AggResult::Histogram(h) = got else {
        panic!("{got:?}");
    };
    assert_eq!(h.format, DocValueFormat::Raw);
    assert_eq!(h.min_doc_count, 0);
    let buckets: Vec<(f64, i64)> = h.buckets.iter().map(|b| (b.key, b.doc_count)).collect();
    assert_eq!(buckets, [(0.0, 3), (20.0, 1)]);
    let sub = &h.buckets[1].aggregations.aggregations[0];
    assert!(matches!(&sub.result, AggResult::Max(m) if m.value == 25.0));
    let empty = h.empty_buckets.expect("a minimum of 0 carries the info");
    assert_eq!(
        (
            empty.interval,
            empty.offset,
            empty.min_bound,
            empty.max_bound
        ),
        (10.0, 0.0, -10.0, f64::NEG_INFINITY),
        "an end not given is infinite, as Java's getEffectiveMin/Max"
    );
    assert_eq!(empty.aggregations.aggregations[0].name, "m");
}

#[test]
fn a_minimum_above_zero_carries_no_empty_bucket_info_and_a_date_field_its_format() {
    let got = answered(
        vec![histogram("h", 1)],
        vec![part(
            "h",
            Format::Date,
            result(vec![(86_400_000.0, 2)], BucketSubs::default()),
        )],
    );
    let AggResult::Histogram(h) = got else {
        panic!("{got:?}");
    };
    assert!(h.empty_buckets.is_none());
    assert!(matches!(h.format, DocValueFormat::DateTime { .. }));
}

#[test]
fn a_histogram_answered_with_another_result_fails_the_shard() {
    let (stub, handlers, _) = setup(0);
    stub.answer_aggs(vec![part("h", Format::Raw, Value::Max(1.0))]);
    let e = query(&handlers, &asking(vec![histogram("h", 1)])).expect_err("not a histogram");
    assert!(message(&e).contains("[h]"), "named: {e:?}");
}

#[test]
fn a_histogram_sub_aggregation_the_request_did_not_ask_for_fails_the_shard() {
    let subs = BucketSubs {
        meta: vec![("x".to_owned(), Format::Raw)],
        empty: vec![Value::Max(f64::NEG_INFINITY)],
        lists: vec![vec![Value::Max(4.0)]],
    };
    let (stub, handlers, _) = setup(0);
    stub.answer_aggs(vec![part("h", Format::Raw, result(vec![(0.0, 1)], subs))]);
    assert!(query(&handlers, &asking(vec![histogram("h", 0)])).is_err());
}

#[test]
fn the_answer_carries_the_compound_order_the_request_sent() {
    use oss_stock_wire::aggs::BucketOrder;
    let mut asked = histogram("h", 1);
    if let Some(o) = asked.numeric_histogram.as_mut() {
        o.order = OrderSpec {
            compound: true,
            items: vec![Order::CountDesc, Order::KeyAsc],
        };
    }
    let got = answered(
        vec![asked],
        vec![part(
            "h",
            Format::Raw,
            result(vec![(0.0, 1), (10.0, 5)], BucketSubs::default()),
        )],
    );
    let AggResult::Histogram(h) = got else {
        panic!("{got:?}");
    };
    assert_eq!(
        h.order,
        BucketOrder::Compound(vec![BucketOrder::CountDesc, BucketOrder::KeyAsc])
    );
    let keys: Vec<f64> = h.buckets.iter().map(|b| b.key).collect();
    assert_eq!(keys, [0.0, 10.0], "by key ascending whatever the order");
}

#[test]
fn an_empty_bucket_sub_aggregation_the_request_did_not_ask_for_fails_the_shard() {
    let mut asked = histogram("h", 0);
    asked.subs = vec![agg("m", AggKind::Max)];
    let subs = BucketSubs {
        meta: vec![("m".to_owned(), Format::Raw)],
        empty: vec![Value::Min(f64::INFINITY)],
        lists: vec![vec![Value::Max(4.0)]],
    };
    let (stub, handlers, _) = setup(0);
    stub.answer_aggs(vec![part("h", Format::Raw, result(vec![(0.0, 1)], subs))]);
    let e = query(&handlers, &asking(vec![asked])).expect_err("a min where a max was asked");
    assert!(message(&e).contains("[m]"), "named: {e:?}");
}
