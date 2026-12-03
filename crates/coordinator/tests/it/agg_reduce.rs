//! docs/specs/coordinator-agg-reduce: each named aggregation reduces across shards.

use oss_coordinator::reduce::aggs::{AggsError, reduce_shards};
use oss_reader::aggs::metric::top_hits::TopHitsResult;
use oss_reader::aggs::partial::Value;

fn named(name: &str, value: Value) -> (String, Value) {
    (name.to_string(), value)
}

#[test]
fn a_name_every_shard_answered_reduces_over_all_of_them() {
    let shards = vec![
        vec![named("s", Value::Sum(1.5)), named("lo", Value::Min(4.0))],
        vec![named("s", Value::Sum(2.0)), named("lo", Value::Min(3.0))],
    ];
    let out = reduce_shards(&shards).expect("reduces");
    assert_eq!(
        out,
        vec![named("s", Value::Sum(3.5)), named("lo", Value::Min(3.0))]
    );
}

#[test]
fn a_name_only_some_shards_have_reduces_over_those() {
    let shards = vec![
        vec![named("a", Value::ValueCount(2))],
        vec![named("b", Value::Max(9.0))],
        vec![named("a", Value::ValueCount(5))],
    ];
    let out = reduce_shards(&shards).expect("reduces");
    assert_eq!(
        out,
        vec![
            named("a", Value::ValueCount(7)),
            named("b", Value::Max(9.0))
        ]
    );
}

#[test]
fn names_come_out_once_in_first_seen_order() {
    let shards = vec![
        vec![named("z", Value::Sum(1.0))],
        vec![named("a", Value::Sum(1.0)), named("z", Value::Sum(1.0))],
    ];
    let out = reduce_shards(&shards).expect("reduces");
    let names: Vec<&str> = out.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["z", "a"]);
}

#[test]
fn values_of_different_kinds_are_refused() {
    let shards = vec![
        vec![named("x", Value::Sum(1.0))],
        vec![named("x", Value::Min(1.0))],
    ];
    assert_eq!(
        reduce_shards(&shards),
        Err(AggsError::Mismatched { name: "x".into() })
    );
}

#[test]
fn top_hits_is_refused_for_the_piece_that_fetches_hits() {
    let shards = vec![vec![named(
        "t",
        Value::TopHits(Box::new(TopHitsResult::empty())),
    )]];
    assert_eq!(
        reduce_shards(&shards),
        Err(AggsError::TopHits { name: "t".into() })
    );
}

#[test]
fn no_shards_or_no_aggregations_give_none() {
    assert_eq!(reduce_shards(&[]), Ok(Vec::new()));
    assert_eq!(reduce_shards(&[Vec::new(), Vec::new()]), Ok(Vec::new()));
}

#[test]
fn a_histogram_filled_past_the_bucket_limit_is_too_many_buckets_not_a_mismatch() {
    use oss_reader::aggs::bucket::histogram::{HistogramResult, HistogramSpec};
    let spec = HistogramSpec {
        interval: 1.0,
        ..HistogramSpec::default()
    };
    let gap = Value::Histogram(Box::new(HistogramResult {
        spec,
        buckets: vec![(0.0, 1), (1_000_000.0, 1)],
        subs: Default::default(),
    }));
    let err = reduce_shards(&[vec![named("h", gap)]]).expect_err("too many buckets");
    assert!(matches!(err, AggsError::TooManyBuckets { made } if made > 65_535));
}

fn scripted(
    reduce: &str,
    states: Vec<oss_reader::aggs::metric::scripted_metric::Constant>,
) -> Value {
    Value::Scripted(Box::new(
        oss_reader::aggs::metric::scripted_metric::ScriptedMetricResult {
            reduce_source: reduce.to_string(),
            reduce_params: oss_reader::aggs::metric::scripted_metric::Constant::Map(Vec::new()),
            states,
            done: None,
        },
    ))
}

// docs/specs/scripted-metric AC-4: the reduce script sees every shard's value, in shard order.
#[test]
fn a_scripted_metric_reduces_every_shards_value_in_order() {
    use oss_reader::aggs::metric::scripted_metric::Constant;
    let reduce = "def out = []; for (s in states) { out.add(s); } return out;";
    let shards = vec![
        vec![named("m", scripted(reduce, vec![Constant::Long(1)]))],
        vec![named("m", scripted(reduce, vec![Constant::Long(2)]))],
        vec![named("m", scripted(reduce, vec![Constant::Long(3)]))],
    ];
    let out = reduce_shards(&shards).expect("reduces");
    let Some((_, Value::Scripted(result))) = out.first() else {
        panic!("a scripted metric: {out:?}");
    };
    assert_eq!(result.states.len(), 3);
    assert_eq!(
        result.done,
        Some(Constant::List(vec![
            Constant::Long(1),
            Constant::Long(2),
            Constant::Long(3)
        ]))
    );
}

// docs/specs/scripted-metric AC-5: a reduce script that throws is named, not a 501.
#[test]
fn a_scripted_metric_whose_reduce_throws_fails_with_its_name() {
    use oss_reader::aggs::metric::scripted_metric::Constant;
    let shards = vec![vec![named(
        "m",
        scripted("return states[0].nope.x;", vec![Constant::Long(1)]),
    )]];
    assert!(matches!(
        reduce_shards(&shards),
        Err(AggsError::Script { ref name, .. }) if name == "m"
    ));
}

/// docs/specs/median-absolute-deviation-agg AC-6: one shard's
/// `median_absolute_deviation` passes through unreduced, as
/// `InternalAggregations.reduce` passes one metric result through; two reduce.
#[test]
fn one_median_absolute_deviation_passes_through_and_two_reduce() {
    use oss_reader::aggs::metric::tdigest::Digest;
    let mad = |values: std::ops::Range<i32>| {
        let mut d = Digest::new(100.0);
        for v in values {
            d.add(f64::from(v * 7 % 1000));
        }
        d.settle();
        Value::MedianAbsoluteDeviation {
            compression: 100.0,
            digest: Some(d),
        }
    };
    let one = mad(0..20_000);
    let out = reduce_shards(&[vec![named("m", one.clone())]]).expect("reduces");
    assert_eq!(out, vec![named("m", one.clone())]);
    let out = reduce_shards(&[vec![named("m", one.clone())], vec![named("m", mad(5..900))]])
        .expect("reduces");
    let [
        (
            _,
            Value::MedianAbsoluteDeviation {
                digest: Some(d), ..
            },
        ),
    ] = out.as_slice()
    else {
        panic!("{out:?}");
    };
    assert_eq!(d.size(), 20_000 + 895);
}
