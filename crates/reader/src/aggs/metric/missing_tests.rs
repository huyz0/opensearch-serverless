//! A numeric metric's `missing` (docs/specs/metric-missing).
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

// ARITH: test sizes are small constants; an overflow panics the test, which
// fails it as it should.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::Arc;

use oss_testkit::index::Spec;

use crate::SharedMapping;
use crate::aggs::metric::collect::tests::{run, shard_of, values};
use crate::aggs::partial::Value;

/// 200 documents with `n` = 0 to 199 and the decimal fields, mapped with
/// fields no document holds: `gone` (long), `gd` (double), `gf` (float),
/// `gh` (half_float), `gs` (scaled_float) and `day` (date).
fn shard() -> crate::OpenShard<oss_blob::Emulator> {
    let mut shard = shard_of(Spec::new("missing", 200).segments_of(50).with_decimals());
    let mut mapping = oss_testkit::index::mapping(&Spec::new("missing", 200).with_decimals());
    mapping.truncate(mapping.len() - 2);
    mapping.push_str(
        r#","gone":{"type":"long"},"gd":{"type":"double"},"gf":{"type":"float"},"gh":{"type":"half_float"},"gs":{"type":"scaled_float","scaling_factor":10},"day":{"type":"date"}}}"#,
    );
    shard.meta.mapping = Arc::new(SharedMapping::from_json(&mapping).expect("mapping"));
    shard
}

fn one(shard: &crate::OpenShard<oss_blob::Emulator>, agg: &str) -> Value {
    let body = format!(r#"{{"size":0,"aggs":{{"a":{agg}}}}}"#);
    values(shard, &body).remove(0)
}

fn refused(shard: &crate::OpenShard<oss_blob::Emulator>, agg: &str) -> String {
    let body = format!(r#"{{"size":0,"aggs":{{"a":{agg}}}}}"#);
    match run(shard, &body) {
        Err(e) => format!("{}: {}", e.failure.kind, e.failure.reason),
        Ok(parts) => panic!("{agg} answered {parts:?}"),
    }
}

// AC-1
#[test]
fn a_document_without_a_value_reads_the_missing_one() {
    let shard = shard();
    assert_eq!(
        one(&shard, r#"{"avg":{"field":"gone","missing":5}}"#),
        Value::Avg {
            sum: 1000.0,
            count: 200
        }
    );
    // An integral double is a long.
    assert_eq!(
        one(&shard, r#"{"sum":{"field":"gone","missing":"2.0"}}"#),
        Value::Sum(400.0)
    );
    // Negative values read through the sortable encodings.
    assert_eq!(
        one(&shard, r#"{"min":{"field":"gd","missing":-1.5}}"#),
        Value::Min(-1.5)
    );
    assert_eq!(
        one(&shard, r#"{"min":{"field":"gf","missing":-0.5}}"#),
        Value::Min(-0.5)
    );
    assert_eq!(
        one(&shard, r#"{"max":{"field":"gf","missing":0.5}}"#),
        Value::Max(0.5)
    );
    assert_eq!(
        one(&shard, r#"{"value_count":{"field":"gone","missing":3}}"#),
        Value::ValueCount(200)
    );
    // A `value_count` only counts, so a fraction is served over a long field.
    assert_eq!(
        one(&shard, r#"{"value_count":{"field":"gone","missing":2.75}}"#),
        Value::ValueCount(200)
    );
    // A document that has a value keeps it.
    assert_eq!(
        one(&shard, r#"{"sum":{"field":"n","missing":1000}}"#),
        Value::Sum(19_900.0)
    );
    assert_eq!(
        one(&shard, r#"{"stats":{"field":"gd","missing":"1e1"}}"#),
        Value::Stats {
            count: 200,
            sum: 2000.0,
            min: 10.0,
            max: 10.0
        }
    );
    match one(&shard, r#"{"extended_stats":{"field":"gd","missing":-2}}"#) {
        Value::ExtendedStats {
            count,
            sum,
            min,
            max,
            sum_of_squares,
            ..
        } => assert_eq!(
            (count, sum, min, max, sum_of_squares),
            (200, -400.0, -2.0, -2.0, 800.0)
        ),
        other => panic!("{other:?}"),
    }
    // Every document reads 7: two hundred values, and no deviation.
    match one(
        &shard,
        r#"{"median_absolute_deviation":{"field":"gone","missing":7}}"#,
    ) {
        Value::MedianAbsoluteDeviation {
            digest: Some(digest),
            ..
        } => {
            assert_eq!(digest.size(), 200);
            assert_eq!(super::mad::median_absolute_deviation(&digest), 0.0);
        }
        other => panic!("{other:?}"),
    }
}

// AC-2
#[test]
fn what_this_node_cannot_encode_or_parse_is_refused() {
    let shard = shard();
    for agg in [
        r#"{"avg":{"field":"gone","missing":"x"}}"#,
        // Stock parses the value on an empty values source too, so that fails first.
        r#"{"avg":{"field":"nope","missing":"x"}}"#,
    ] {
        assert_eq!(
            refused(&shard, agg),
            r#"number_format_exception: For input string: "x""#
        );
    }
    assert_eq!(
        refused(&shard, r#"{"avg":{"field":"gone","missing":true}}"#),
        r#"number_format_exception: For input string: "true""#
    );
    for (agg, what) in [
        (
            r#"{"avg":{"field":"gone","missing":"2.75"}}"#,
            " over the long field [gone]",
        ),
        (
            r#"{"avg":{"field":"gone","missing":"NaN"}}"#,
            " over the long field [gone]",
        ),
        (
            r#"{"avg":{"field":"gone","missing":1e19}}"#,
            " over the long field [gone]",
        ),
        (
            r#"{"avg":{"field":"gf","missing":0.1}}"#,
            " over the float field [gf]",
        ),
        (
            r#"{"avg":{"field":"gh","missing":1}}"#,
            " over the half_float field [gh]",
        ),
        (
            r#"{"avg":{"field":"gs","missing":1}}"#,
            " over the scaled_float field [gs]",
        ),
        (
            r#"{"avg":{"field":"day","missing":1}}"#,
            " over the date field [day]",
        ),
        (
            r#"{"avg":{"field":"nope","missing":1}}"#,
            " without a mapped field",
        ),
    ] {
        assert_eq!(
            refused(&shard, agg),
            format!(
                "illegal_argument_exception: the [missing] of a [avg] aggregation{what} is not \
                 supported by this node yet"
            ),
            "{agg}"
        );
    }
    crate::painless_switch::set_for_this_thread(true);
    assert!(
        refused(&shard, r#"{"avg":{"script":"1","missing":1}}"#)
            .contains("the [missing] of a [avg] aggregation over a script is not supported")
    );
    // A field the aggregation does not read fails as it did.
    assert!(
        refused(&shard, r#"{"avg":{"field":"tag","missing":1}}"#)
            .contains("Field [tag] of type [keyword] is not supported for aggregation [avg]")
    );
}

// AC-4
#[test]
fn percentiles_and_percentile_ranks_read_the_missing_value() {
    let shard = shard();
    for agg in [
        r#"{"percentiles":{"field":"gd","missing":-3,"percents":[50]}}"#,
        r#"{"percentile_ranks":{"field":"gd","missing":-3,"values":[-3]}}"#,
    ] {
        match one(&shard, agg) {
            Value::Percentiles {
                digest: Some(digest),
                ..
            } => {
                assert_eq!(digest.size(), 200, "{agg}");
                assert_eq!(digest.quantile(0.5), -3.0, "{agg}");
            }
            other => panic!("{agg}: {other:?}"),
        }
    }
    assert!(
        refused(&shard, r#"{"percentiles":{"field":"gone","missing":0.5}}"#)
            .contains("the [missing] of a [percentiles] aggregation over the long field [gone]")
    );
}
