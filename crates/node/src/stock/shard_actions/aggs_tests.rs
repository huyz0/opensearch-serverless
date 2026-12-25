//! A query phase's aggregations: the numeric metrics answered as the
//! `InternalAggregations` a Java shard writes, every other one refused by
//! name.

use oss_reader::aggs::partial::{Format, Partial, Value};
use oss_stock_wire::aggs::{AggResult, InternalAggregations};
use oss_stock_wire::search::SearchSource;
use oss_transport::actions::search_shard::HitOptions;
use oss_transport::actions::search_shard::aggs::{AggKind, AggRequest};
use oss_transport::stream::Input;

use super::search_tests::{ILLEGAL_STATE, query, setup};
use super::tests::{ILLEGAL_ARGUMENT, kind, message};

const AGGS: &str = include_str!("../../../../stock-wire/tests/fixtures/aggs-3.10.0.txt");

/// A result Java 3.10.0 wrote, from the `oss-stock-wire` recordings.
fn recorded(name: &str) -> InternalAggregations {
    let hex = AGGS
        .lines()
        .find_map(|l| l.strip_prefix(&format!("{name} ")))
        .unwrap_or_else(|| panic!("{name}"));
    let bytes: Vec<u8> = hex
        .as_bytes()
        .chunks(2)
        .map(|c| u8::from_str_radix(std::str::from_utf8(c).unwrap(), 16).unwrap())
        .collect();
    InternalAggregations::read(&mut Input::new(&bytes)).unwrap()
}

fn agg(name: &str, kind: AggKind) -> AggRequest {
    AggRequest {
        name: name.to_owned(),
        kind,
        field: "n".to_owned(),
        precision_threshold: None,
        percentiles: None,
        terms: None,
        histogram: None,
        ranges: None,
        geo: None,
        rare: None,
        multi: None,
        wrap_longitude: true,
        subs: Vec::new(),
    }
}

fn part(name: &str, format: Format, value: Value) -> Partial {
    Partial {
        name: name.to_owned(),
        format,
        value,
    }
}

/// The recorded query phase asking `aggs`, size 0.
fn asking(aggs: Vec<AggRequest>) -> oss_stock_wire::search::ShardSearchRequest {
    let (_, _, mut asked) = setup(0);
    let mut source = asked.source.as_ref().unwrap().source().clone();
    source.query = None;
    source.size = 0;
    source.aggregations = aggs;
    asked.source = Some(SearchSource::new(&source, &HitOptions::default()).unwrap());
    asked
}

fn metrics() -> (Vec<AggRequest>, Vec<Partial>) {
    (
        vec![
            agg("lo", AggKind::Min),
            agg("hi", AggKind::Max),
            agg("s", AggKind::Sum),
            agg("av", AggKind::Avg),
            agg("c", AggKind::ValueCount),
            agg("st", AggKind::Stats),
        ],
        vec![
            part("lo", Format::Raw, Value::Min(1.5)),
            part("hi", Format::Raw, Value::Max(f64::NEG_INFINITY)),
            part("s", Format::Boolean, Value::Sum(12.25)),
            part(
                "av",
                Format::Date,
                Value::Avg {
                    sum: 3.0e12,
                    count: 2,
                },
            ),
            part("c", Format::Raw, Value::ValueCount(300)),
            part(
                "st",
                Format::Raw,
                // The recording's values: `InternalStats(count 3, sum 1,
                // min 5, max 9)`.
                Value::Stats {
                    count: 3,
                    sum: 1.0,
                    min: 5.0,
                    max: 9.0,
                },
            ),
        ],
    )
}

#[test]
fn numeric_metrics_are_answered_as_a_java_shard_writes_them() {
    let (stub, handlers, _) = setup(0);
    let (asked, parts) = metrics();
    stub.answer_aggs(parts);
    let result = query(&handlers, &asking(asked.clone())).expect("answered");
    let (source, _) = stub.searches().pop().unwrap();
    assert_eq!(source.aggregations, asked, "the reader got the aggregations");
    let bytes = result.aggregations.expect("aggregations");
    let aggs = InternalAggregations::read(&mut Input::new(&bytes)).unwrap();
    let names: Vec<&str> = aggs.aggregations.iter().map(|a| a.name.as_str()).collect();
    assert_eq!(names, ["lo", "hi", "s", "av", "c", "st"], "request order");
    // Each result equals the one Java wrote for the same values.
    let java_min = &recorded("min.meta").aggregations[0];
    assert_eq!(aggs.aggregations[0].result, java_min.result);
    let java_max = &recorded("max.empty").aggregations[0];
    assert_eq!(aggs.aggregations[1].result, java_max.result);
    let java_avg = &recorded("avg.date").aggregations[0];
    assert_eq!(
        aggs.aggregations[3].result, java_avg.result,
        "the default date format, as DateFieldMapper's"
    );
    let java_count = &recorded("value_count").aggregations[0];
    assert_eq!(aggs.aggregations[4].result, java_count.result);
    let java_stats = &recorded("stats").aggregations[0];
    assert_eq!(aggs.aggregations[5].result, java_stats.result);
    let AggResult::Sum(sum) = &aggs.aggregations[2].result else {
        panic!("{:?}", aggs.aggregations[2]);
    };
    assert_eq!(sum.format, oss_stock_wire::DocValueFormat::Boolean);
    assert!(aggs.aggregations.iter().all(|a| a.metadata.is_none()));
}

#[test]
fn a_search_without_aggregations_answers_none() {
    let (_stub, handlers, asked) = setup(1);
    assert!(query(&handlers, &asked).unwrap().aggregations.is_none());
}

#[test]
fn other_aggregations_are_refused_by_name_before_the_reader() {
    let (stub, handlers, _) = setup(0);
    for kind_asked in [AggKind::Cardinality, AggKind::GeoCentroid, AggKind::GeoBounds] {
        let other = agg("t", kind_asked);
        let e = query(&handlers, &asking(vec![agg("lo", AggKind::Min), other]))
            .expect_err("refused");
        assert_eq!(kind(&e), Some(ILLEGAL_ARGUMENT));
        assert_eq!(
            message(&e),
            format!(
                "a {} aggregation on a shard a rust node holds is not served yet",
                kind_asked.name()
            )
        );
    }
    assert!(stub.searches().is_empty());
}

#[test]
fn a_reader_answering_other_aggregations_fails_the_shard() {
    let (asked, parts) = metrics();
    let mut renamed = parts.clone();
    renamed[0].name = "other".to_owned();
    let mut retyped = parts.clone();
    retyped[1].value = Value::Min(1.0);
    let mut keyed = parts.clone();
    keyed[2].format = Format::Double;
    let cases = [
        (parts[..5].to_vec(), "5 aggregations for 6"),
        (renamed, "[lo] with another result"),
        (retyped, "[hi] with another result"),
        (keyed, "[s] with another result"),
    ];
    for (answer, named) in cases {
        let (stub, handlers, _) = setup(1);
        stub.answer_aggs(answer);
        let e = query(&handlers, &asking(asked.clone())).expect_err(named);
        assert_eq!(kind(&e), Some(ILLEGAL_STATE), "{named}");
        assert!(message(&e).contains(named), "{named}: {e:?}");
    }
}

#[test]
fn a_search_of_one_shard_answers_its_aggregations_with_its_hits() {
    let (stub, handlers, _) = setup(2);
    let (asked, parts) = metrics();
    stub.answer_aggs(parts);
    let mut one = asking(asked);
    one.number_of_shards = 1;
    let answer = super::tests::call(
        &handlers,
        oss_stock_wire::search::actions::QUERY,
        &super::search_tests::bytes_of(&one),
    )
    .unwrap();
    let both =
        oss_stock_wire::search::QueryFetchSearchResult::read(&mut Input::new(&answer)).unwrap();
    let oss_stock_wire::search::QuerySearchResult::Result(result) = &both.query else {
        panic!("null");
    };
    let bytes = result.aggregations.as_ref().expect("aggregations");
    let aggs = InternalAggregations::read(&mut Input::new(bytes)).unwrap();
    assert_eq!(aggs.aggregations.len(), 6);
    assert_eq!(result.top_docs.total.value, 2);
    assert!(both.fetch.hits.hits.is_empty(), "size 0 fetches nothing");
}

#[test]
fn many_long_names_fit_the_bound_their_lengths_set() {
    let (stub, handlers, _) = setup(0);
    let name = |i: usize| format!("{i:0>1100}");
    let asked: Vec<AggRequest> = (0..64).map(|i| agg(&name(i), AggKind::Avg)).collect();
    let parts = (0..64)
        .map(|i| {
            part(
                &name(i),
                Format::Date,
                Value::Avg {
                    sum: 1.0,
                    count: 1,
                },
            )
        })
        .collect();
    stub.answer_aggs(parts);
    let result = query(&handlers, &asking(asked)).expect("answered");
    assert!(result.aggregations.unwrap().len() > 64 << 10, "past a fixed 64 KiB");
}
