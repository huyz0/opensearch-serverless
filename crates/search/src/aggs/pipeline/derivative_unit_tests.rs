//! A `derivative`'s `unit`: parsed as the builder's `xAxisUnits`, and
//! written as `InternalDerivative`'s `normalized_value`.
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use super::parent_parse_tests::{pipe, request};
use super::parent_tests::{applied, parent};
use super::{PipelineAgg, PipelineKind, SiblingOptions};
use crate::dsl::parse_chunks;

fn unit_of(unit: &str) -> Result<f64, String> {
    let body = request(
        "h",
        &pipe(
            "h",
            "d",
            "derivative",
            &format!(r#""buckets_path":"s","unit":"{unit}""#),
        ),
    );
    let source = parse_chunks([body.as_bytes()]).map_err(|e| e.into_failure().reason)?;
    match source.pipelines.first().and_then(|p| p.options.as_deref()) {
        Some(SiblingOptions::Unit(ms)) => Ok(*ms),
        other => panic!("{unit}: {other:?}"),
    }
}

fn derivative(unit: f64) -> PipelineAgg {
    PipelineAgg {
        options: Some(Box::new(SiblingOptions::Unit(unit))),
        ..parent("d", PipelineKind::Derivative, "s", false)
    }
}

#[test]
fn a_unit_is_a_calendar_units_base_duration_or_a_time_value() {
    for (unit, ms) in [
        ("day", 86_400_000.0),
        ("1d", 86_400_000.0),
        ("1M", 2_629_746_000.0),
        ("month", 2_629_746_000.0),
        ("1y", 31_556_952_000.0),
        ("quarter", 7_889_238_000.0),
        ("1w", 604_800_000.0),
        ("1m", 60_000.0),
        ("1s", 1_000.0),
        ("10s", 10_000.0),
        ("90m", 5_400_000.0),
        ("2d", 172_800_000.0),
        ("250ms", 250.0),
    ] {
        assert_eq!(unit_of(unit), Ok(ms), "{unit}");
    }
    let refused = unit_of("1x").expect_err("refused");
    assert!(refused.contains("failed to parse"), "{refused}");
}

#[test]
fn each_result_is_also_written_per_unit_of_the_keys_distance() {
    // Keys a day apart, then two days: the second gap halves the rate.
    let body = r#"{"buckets":[{"key":0,"doc_count":1,"s":{"value":10.0}},{"key":86400000,"doc_count":1,"s":{"value":25.0}},{"key":259200000,"doc_count":1,"s":{"value":5.0}}]}"#;
    assert_eq!(
        applied(&[&derivative(3_600_000.0)], body, false),
        r#"{"buckets":[{"key":0,"doc_count":1,"s":{"value":10.0}},{"key":86400000,"doc_count":1,"s":{"value":25.0},"d":{"value":15.0,"normalized_value":0.625}},{"key":259200000,"doc_count":1,"s":{"value":5.0},"d":{"value":-20.0,"normalized_value":-0.4166666666666667}}]}"#
    );
    // A gap's result is null, and so is its normalized value.
    let gap = body.replace(r#""s":{"value":25.0}"#, r#""s":{"value":null}"#);
    let out = applied(&[&derivative(86_400_000.0)], &gap, false);
    assert!(
        out.contains(r#""d":{"value":null,"normalized_value":null}"#),
        "{out}"
    );
}
