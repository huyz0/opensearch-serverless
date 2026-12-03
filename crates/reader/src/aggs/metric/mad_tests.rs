//! `median_absolute_deviation` parsed, reduced and written against the
//! recorded Java (docs/specs/median-absolute-deviation-agg).
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use crate::aggs::metric::Metric;
use crate::aggs::metric::partial::reduce_mad;
use crate::aggs::metric::render::write_body;
use crate::aggs::metric::tdigest::Digest;
use crate::aggs::metric::typed::{scoped, write_key};
use crate::aggs::partial::{Format, Value};
use crate::dsl::parse_chunks;

const RECORDED: &str =
    include_str!("../../../../../fixtures/median-absolute-deviation/java-mad-3.10.0.txt");

fn recorded(name: &str) -> String {
    let line = RECORDED
        .lines()
        .find(|l| l.starts_with(&format!("{name} ")))
        .unwrap_or_else(|| panic!("no fixture {name}"));
    let json = line.split_once(' ').expect("json").1;
    json.strip_prefix(r#"{"m":{"#)
        .and_then(|j| j.strip_suffix("}}"))
        .unwrap_or(json)
        .to_owned()
}

/// `MadRecordings.spread`: a linear congruential sequence over [0, 1000).
fn spread(n: usize, seed: i64) -> Vec<f64> {
    let mut s = seed;
    (0..n)
        .map(|_| {
            s = s
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            #[allow(clippy::cast_sign_loss, clippy::cast_precision_loss)]
            let v = (((s as u64) >> 33) % 100_000) as f64 / 100.0;
            v
        })
        .collect()
}

/// A shard's result over `values`, as the collector leaves it: built value
/// by value, then settled; `None` with no values.
fn shard(compression: f64, values: &[f64]) -> Value {
    let digest = (!values.is_empty()).then(|| {
        let mut d = Digest::new(compression);
        for v in values {
            d.add(*v);
        }
        d.settle();
        d
    });
    Value::MedianAbsoluteDeviation {
        compression,
        digest,
    }
}

fn written(value: &Value) -> String {
    let mut out = Vec::new();
    write_body(&mut out, Format::Raw, value).expect("writes");
    String::from_utf8(out).expect("utf-8")
}

/// What a search answers: the shards' results reduced, then written.
fn searched(compression: f64, shards: &[&[f64]]) -> String {
    let parts: Vec<Value> = shards.iter().map(|v| shard(compression, v)).collect();
    written(&reduce_mad(&parts).expect("reduces"))
}

// AC-1
#[test]
fn each_value_set_gives_the_value_java_wrote() {
    let cases: [(&str, f64, Vec<f64>); 9] = [
        ("one", 1000.0, vec![7.5]),
        ("ten", 1000.0, (1..=10).map(f64::from).collect()),
        ("skewed", 1000.0, vec![1.0, 1.0, 2.0, 2.0, 4.0, 6.0, 9.0]),
        ("negative", 1000.0, vec![-5.0, -1.0, 0.0, 0.5, 3.0, 100.0]),
        ("spread.1000", 1000.0, spread(1000, 1)),
        ("spread.20000", 1000.0, spread(20_000, 2)),
        ("spread.20000.c100", 100.0, spread(20_000, 2)),
        ("spread.5000.c1", 1.0, spread(5000, 3)),
        (
            "date",
            1000.0,
            vec![
                1_577_836_800_000.0,
                1_577_923_200_000.0,
                1_578_268_800_000.0,
            ],
        ),
    ];
    for (name, compression, values) in &cases {
        assert_eq!(
            written(&shard(*compression, values)),
            recorded(name),
            "{name}"
        );
    }
    // A search reduces even one shard's result, which Java compressed first.
    for (name, compression, values) in [
        ("ten.reduced", 1000.0, (1..=10).map(f64::from).collect()),
        ("spread.20000.reduced", 1000.0, spread(20_000, 2)),
        ("spread.20000.c100.reduced", 100.0, spread(20_000, 2)),
        ("spread.5000.c1.reduced", 1.0, spread(5000, 3)),
    ] {
        assert_eq!(searched(compression, &[&values]), recorded(name), "{name}");
    }
}

// AC-2
#[test]
fn no_value_writes_null_and_shards_reduce_as_java_reduces() {
    assert_eq!(written(&shard(1000.0, &[])), recorded("empty"));
    assert_eq!(searched(1000.0, &[&[], &[]]), recorded("reduced.empty"));
    let (a, b) = (spread(3000, 4), spread(5000, 5));
    assert_eq!(searched(1000.0, &[&a, &[], &b]), recorded("reduced"));
    let mixed = [shard(1000.0, &a), Value::ValueCount(1)];
    assert!(reduce_mad(&mixed).is_none());
    let mut key = Vec::new();
    scoped(true, || {
        write_key(&mut key, "m", &shard(1000.0, &a), Format::Raw)
    })
    .expect("writes");
    assert_eq!(key, br#""median_absolute_deviation#m""#);
}

fn reason(agg: &str) -> String {
    let body = format!(r#"{{"aggs":{{"m":{{"median_absolute_deviation":{agg}}}}}}}"#);
    let failure = parse_chunks([body.as_bytes()])
        .expect_err("refused")
        .into_failure();
    let cause = failure
        .cause
        .as_deref()
        .map(|c| c.reason.clone())
        .unwrap_or_default();
    format!("{} | {cause}", failure.reason)
}

fn fail_message(name: &str) -> String {
    recorded(name)
}

// AC-3
#[test]
fn compression_is_read_defaulted_and_refused_as_java_does() {
    let parsed = |body: &str| {
        let text = format!(r#"{{"aggs":{{"m":{{"median_absolute_deviation":{body}}}}}}}"#);
        let source = parse_chunks([text.as_bytes()]).expect("parses");
        let agg = &source.aggs[0];
        assert_eq!(agg.metric, Metric::MedianAbsoluteDeviation);
        (agg.field.clone(), agg.percentiles.compression)
    };
    assert_eq!(parsed(r#"{"field":"n"}"#), ("n".to_owned(), 1000.0));
    assert_eq!(parsed(r#"{"field":"n","compression":50}"#).1, 50.0);
    assert_eq!(parsed(r#"{"field":"n","compression":"2.5"}"#).1, 2.5);
    for (bad, fixture) in [
        ("0", "fail.compression"),
        ("-2.5", "fail.compression_negative"),
    ] {
        let got = reason(&format!(r#"{{"field":"n","compression":{bad}}}"#));
        let want = format!(
            "] [median_absolute_deviation] failed to parse field [compression] | {}",
            fail_message(fixture)
        );
        assert!(
            got.starts_with("[1:") && got.ends_with(&want),
            "{bad}: {got}"
        );
    }
    assert!(
        reason(r#"{"field":"n","compression":"x"}"#)
            .contains("failed to parse field [compression]")
    );
    assert!(
        reason(r#"{"field":"n","nope":1}"#)
            .contains("[median_absolute_deviation] unknown field [nope]")
    );
    for key in ["missing", "format", "value_type"] {
        let got = reason(&format!(r#"{{"field":"n","{key}":"x"}}"#));
        assert!(
            got.contains(&format!(
                "the [median_absolute_deviation] aggregation's [{key}]"
            )),
            "{key}: {got}"
        );
    }
}

// AC-4
#[test]
fn a_number_is_read_and_a_date_is_refused_as_java_refuses_it() {
    use crate::aggs::metric::resolve::Resolved;
    use crate::aggs::metric::resolve_geo_tests::resolved_in;
    let mapping =
        r#"{"properties":{"n":{"type":"long"},"d":{"type":"date"},"f":{"type":"double"}}}"#;
    let agg = |field: &str| format!(r#"{{"median_absolute_deviation":{{"field":"{field}"}}}}"#);
    assert!(matches!(
        resolved_in(mapping, &agg("n")),
        Ok(Resolved::Numeric(Format::Raw))
    ));
    assert!(matches!(
        resolved_in(mapping, &agg("f")),
        Ok(Resolved::Numeric(Format::Raw))
    ));
    assert_eq!(
        resolved_in(mapping, &agg("d")).err().as_deref(),
        Some(
            "Field [d] of type [date] is not supported for aggregation [median_absolute_deviation]"
        )
    );
}
