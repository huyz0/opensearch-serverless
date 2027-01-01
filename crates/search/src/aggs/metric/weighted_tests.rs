//! `weighted_avg` parsed, collected, reduced and written
//! (docs/specs/weighted-avg-agg).
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

// ARITH: test sizes are small constants; an overflow panics the test, which
// fails it as it should.
#![allow(clippy::arithmetic_side_effects, clippy::cast_precision_loss)]

use std::sync::Arc;

use oss_testkit::index::{Spec, doc_double, doc_multi};

use crate::SharedMapping;
use crate::aggs::metric::collect::tests::{run, shard_of, source, values};
use crate::aggs::metric::partial::reduce_scalar;
use crate::aggs::metric::render::write_body;
use crate::aggs::metric::typed::{scoped, write_key};
use crate::aggs::partial::{Format, Value};

const DOCS: usize = 200;

/// 200 documents over four segments with `n` = 0 to 199, the decimal and
/// multi-valued fields, and the mapped fields no document holds: `gone`
/// (long) and `day` (date).
fn shard() -> crate::test_shard::TestShard {
    let spec = || {
        Spec::new("weighted", DOCS)
            .with_decimals()
            .with_multi_values()
    };
    let mut shard = shard_of(spec().segments_of(50));
    let mut mapping = oss_testkit::index::mapping(&spec());
    mapping.truncate(mapping.len() - 2);
    mapping.push_str(r#","gone":{"type":"long"},"day":{"type":"date"}}}"#);
    shard.meta.mapping = Arc::new(SharedMapping::from_json(&mapping).expect("mapping"));
    shard
}

fn one(shard: &crate::test_shard::TestShard, agg: &str) -> Value {
    let body = format!(r#"{{"size":0,"aggs":{{"a":{{"weighted_avg":{agg}}}}}}}"#);
    values(shard, &body).remove(0)
}

fn refused(shard: &crate::test_shard::TestShard, agg: &str) -> String {
    let body = format!(r#"{{"size":0,"aggs":{{"a":{{"weighted_avg":{agg}}}}}}}"#);
    match run(shard, &body) {
        Err(e) => format!("{} {}: {}", e.status, e.failure.kind, e.failure.reason),
        Ok(parts) => panic!("{agg} answered {parts:?}"),
    }
}

/// The parse failure of `agg`, with its causes.
fn unparsed(agg: &str) -> String {
    let body = format!(r#"{{"aggs":{{"a":{{"weighted_avg":{agg}}}}}}}"#);
    match crate::dsl::parse_chunks([body.as_bytes()]) {
        Err(e) => format!("{e:?}"),
        Ok(_) => panic!("{agg} parsed"),
    }
}

fn written(value: &Value) -> String {
    let mut out = Vec::new();
    write_body(&mut out, Format::Raw, value).expect("writes");
    String::from_utf8(out).expect("utf-8")
}

// AC-1
#[test]
fn each_value_counts_its_documents_weight() {
    let shard = shard();
    let (sum, weight) = (0..DOCS).fold((0.0, 0.0), |(s, w), i| {
        (s + doc_double(i) * i as f64, w + i as f64)
    });
    assert_eq!(
        one(&shard, r#"{"value":{"field":"d"},"weight":{"field":"n"}}"#),
        Value::WeightedAvg { sum, weight }
    );
    // Each of a document's values counts its weight once.
    let (sum, weight) = (0..DOCS).fold((0.0, 0.0), |(s, w), i| {
        let [a, b] = doc_multi(i);
        (s + (a + b) as f64 * i as f64, w + 2.0 * i as f64)
    });
    assert_eq!(
        one(&shard, r#"{"value":{"field":"mv"},"weight":{"field":"n"}}"#),
        Value::WeightedAvg { sum, weight }
    );
    // A date reads its milliseconds, as a number.
    assert_eq!(
        one(
            &shard,
            r#"{"value":{"field":"day"},"weight":{"field":"n"}}"#
        ),
        Value::WeightedAvg {
            sum: 0.0,
            weight: 0.0
        }
    );
}

// AC-2
#[test]
fn a_missing_stands_in_for_a_value_or_a_weight() {
    let shard = shard();
    let n: f64 = (0..DOCS).map(|i| i as f64).sum();
    assert_eq!(
        one(
            &shard,
            r#"{"value":{"field":"n"},"weight":{"field":"gone","missing":2}}"#
        ),
        Value::WeightedAvg {
            sum: 2.0 * n,
            weight: 2.0 * DOCS as f64
        }
    );
    assert_eq!(
        one(
            &shard,
            r#"{"value":{"field":"gone","missing":"3"},"weight":{"field":"n"}}"#
        ),
        Value::WeightedAvg {
            sum: 3.0 * n,
            weight: n
        }
    );
    // A field no mapping names reads nothing.
    assert_eq!(
        one(
            &shard,
            r#"{"value":{"field":"n"},"weight":{"field":"nowhere"}}"#
        ),
        Value::WeightedAvg {
            sum: 0.0,
            weight: 0.0
        }
    );
    assert_eq!(
        refused(
            &shard,
            r#"{"value":{"field":"n"},"weight":{"field":"n","missing":1.5}}"#
        ),
        "400 illegal_argument_exception: the [missing] of a [weighted_avg] aggregation over \
         the long field [n] is not supported by this node yet"
    );
}

// AC-3
#[test]
fn a_document_with_several_weights_fails_the_shard() {
    let shard = shard();
    assert_eq!(
        refused(&shard, r#"{"value":{"field":"n"},"weight":{"field":"mv"}}"#),
        "500 aggregation_execution_exception: Encountered more than one weight for a single \
         document. Use a script to combine multiple weights-per-doc into a single value."
    );
    assert_eq!(
        refused(
            &shard,
            r#"{"value":{"field":"n"},"weight":{"field":"tag"}}"#
        ),
        "400 illegal_argument_exception: Field [tag] of type [keyword] is not supported for \
         aggregation [weighted_avg]"
    );
}

// AC-4
#[test]
fn shards_reduce_by_compensated_sums_and_write_the_average() {
    let parts = [
        Value::WeightedAvg {
            sum: 10.0,
            weight: 4.0,
        },
        Value::WeightedAvg {
            sum: 2.0,
            weight: 0.0,
        },
        Value::WeightedAvg {
            sum: 3.0,
            weight: 1.0,
        },
    ];
    let reduced = reduce_scalar(&parts).expect("reduces");
    assert_eq!(
        reduced,
        Value::WeightedAvg {
            sum: 15.0,
            weight: 5.0
        }
    );
    assert_eq!(written(&reduced), r#""value":3.0"#);
    // No weight: no value.
    assert_eq!(
        written(&Value::WeightedAvg {
            sum: 0.0,
            weight: 0.0
        }),
        r#""value":null"#
    );
    let mut key = Vec::new();
    scoped(true, || write_key(&mut key, "a", &reduced, Format::Raw)).expect("writes");
    assert_eq!(
        String::from_utf8(key).expect("utf-8"),
        r#""weighted_avg#a""#
    );
}

// AC-5
#[test]
fn a_bucket_holds_a_weighted_avg_of_its_documents() {
    let shard = shard();
    let body = r#"{"size":0,"aggs":{"h":{"histogram":{"field":"n","interval":100},
        "aggs":{"w":{"weighted_avg":{"value":{"field":"n"},"weight":{"field":"n"}}}}}}}"#;
    let hits = crate::search::search(
        &shard,
        "idx",
        &source(body),
        &lucene_analysis::Analyzer::standard(None),
    )
    .expect("searches");
    let mut out = Vec::new();
    crate::response::write_response(&mut out, &shard, "idx", "node", &hits, 1, &mut |_| Ok(()))
        .expect("writes");
    let text = String::from_utf8(out).expect("utf-8");
    // Sum of squares over the sum, for 0..99 and 100..199.
    let avg = |lo: usize| {
        let (s, w) = (lo..lo + 100).fold((0.0, 0.0), |(s, w), i| {
            let i = i as f64;
            (s + i * i, w + i)
        });
        s / w
    };
    for (key, lo) in [("0.0", 0), ("100.0", 100)] {
        let mut expected = Vec::new();
        crate::aggs::metric::double::write_java_double(&mut expected, avg(lo)).expect("writes");
        let expected = format!(
            r#"{{"key":{key},"doc_count":100,"w":{{"value":{}}}}}"#,
            String::from_utf8(expected).expect("utf-8")
        );
        assert!(text.contains(&expected), "{expected} in {text}");
    }
}

// AC-6
#[test]
fn the_body_is_read_as_stock_reads_it() {
    let cases = [
        (
            r#"{"value":{"field":"n"},"weight":{"field":"n"},"bogus":1}"#,
            "[weighted_avg] unknown field [bogus]",
        ),
        (
            r#"{"value":"n","weight":{"field":"n"}}"#,
            "[weighted_avg] value doesn't support values of type: VALUE_STRING",
        ),
        (
            r#"{"value":{"field":"n","fild":1},"weight":{"field":"n"}}"#,
            "[field_config] unknown field [fild]",
        ),
        (
            r#"{"value":{"field":1},"weight":{"field":"n"}}"#,
            "[field_config] field doesn't support values of type: VALUE_NUMBER",
        ),
        (
            r#"{"value":{"field":"n","missing":{}},"weight":{"field":"n"}}"#,
            "[field_config] missing doesn't support values of type: START_OBJECT",
        ),
        (
            r#"{"value":{"missing":1},"weight":{"field":"n"}}"#,
            "[field] and [script] cannot both be null.",
        ),
        (
            r#"{"value":{"field":"n"}}"#,
            "Could not find field name [weight] in multiValuesSource",
        ),
        (
            r#"{"value":{"field":"n"},"weight":{"field":"n"},"format":"0.0"}"#,
            "the [weighted_avg] aggregation's [format]",
        ),
        (
            r#"{"value":{"script":"1"},"weight":{"field":"n"}}"#,
            "the [weighted_avg] aggregation's [value.script]",
        ),
    ];
    for (agg, found) in cases {
        let error = unparsed(agg);
        assert!(error.contains(found), "{agg}: {error}");
    }
}

#[test]
fn a_field_weighted_avg_cannot_read_is_refused() {
    let mut shard = shard();
    let mut mapping = oss_testkit::index::mapping(&Spec::new("weighted", DOCS));
    mapping.truncate(mapping.len() - 2);
    mapping.push_str(r#","quiet":{"type":"long","doc_values":false},"words":{"type":"text"}}}"#);
    shard.meta.mapping = Arc::new(SharedMapping::from_json(&mapping).expect("mapping"));
    let quiet = refused(
        &shard,
        r#"{"value":{"field":"quiet"},"weight":{"field":"n"}}"#,
    );
    assert!(
        quiet.starts_with("400 illegal_argument_exception: Can't load fielddata on [quiet]"),
        "{quiet}"
    );
    let weight = refused(
        &shard,
        r#"{"value":{"field":"n"},"weight":{"field":"quiet"}}"#,
    );
    assert!(
        weight.contains("Can't load fielddata on [quiet]"),
        "{weight}"
    );
    let words = refused(
        &shard,
        r#"{"value":{"field":"words"},"weight":{"field":"n"}}"#,
    );
    assert!(words.starts_with("400 "), "{words}");
    assert!(words.contains("[words]"), "{words}");
}
