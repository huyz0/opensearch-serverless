//! `geo_distance` parsed and written out.
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use super::range::{RangeBucket, RangeResult, RangeSpec};
use super::range_render::write_range;
use crate::aggs::metric::{Metric, MetricAgg};
use crate::aggs::partial::Format;
use crate::dsl::parse_chunks;

const RANGES: &str = r#""ranges":[{"to":500},{"from":500,"to":5000},{"from":5000}]"#;

fn parsed(body: &str) -> Result<Vec<MetricAgg>, String> {
    let text = format!(r#"{{"aggs":{{"d":{{"geo_distance":{body}}}}}}}"#);
    parse_chunks([text.as_bytes()])
        .map(|s| s.aggs)
        .map_err(|e| {
            let failure = e.into_failure();
            let mut text = failure.reason.clone();
            if let Some(cause) = &failure.cause {
                text.push_str(" | ");
                text.push_str(&cause.reason);
            }
            text
        })
}

fn spec_of(body: &str) -> RangeSpec {
    let mut aggs = parsed(body).expect("parses");
    assert_eq!(aggs[0].metric, Metric::GeoDistance);
    *aggs.remove(0).range.expect("a range spec")
}

#[test]
fn the_origin_comes_in_every_point_form_and_under_its_aliases() {
    for origin in [
        r#""origin":{"lat":47.5,"lon":-122.25}"#,
        r#""origin":"47.5,-122.25""#,
        r#""origin":[-122.25,47.5]"#,
        r#""center":"47.5,-122.25""#,
        r#""point":"47.5,-122.25""#,
        r#""por":"47.5,-122.25""#,
    ] {
        let spec = spec_of(&format!(r#"{{"field":"p",{origin},{RANGES}}}"#));
        let geo = spec.geo.expect("a geo spec");
        assert_eq!(geo.origin, (47.5, -122.25), "{origin}");
        assert!(!geo.plane && geo.unit_meters == 1.0 && geo.missing.is_none());
    }
}

#[test]
fn unit_distance_type_missing_and_keyed_are_read() {
    let spec = spec_of(&format!(
        r#"{{"field":"p","origin":"1,2","unit":"km","distance_type":"PLANE","missing":"3,4","keyed":true,{RANGES}}}"#
    ));
    let geo = spec.geo.expect("a geo spec");
    assert_eq!(geo.unit_meters, 1000.0);
    assert!(geo.plane && spec.keyed);
    assert_eq!(geo.missing, Some((3.0, 4.0)));
}

#[test]
fn ranges_sort_and_an_open_lower_end_is_negative_infinity() {
    let spec = spec_of(r#"{"field":"p","origin":"0,0","ranges":[{"from":5},{"to":1},{}]}"#);
    let ends: Vec<(f64, f64)> = spec.ranges.iter().map(|r| (r.from, r.to)).collect();
    assert_eq!(
        ends,
        [
            (f64::NEG_INFINITY, 1.0),
            (f64::NEG_INFINITY, f64::INFINITY),
            (5.0, f64::INFINITY)
        ]
    );
}

#[test]
fn no_ranges_parse_and_fail_the_shard_instead() {
    for body in [
        r#"{"field":"p","origin":"0,0"}"#,
        r#"{"field":"p","origin":"0,0","ranges":[]}"#,
    ] {
        let spec = spec_of(body);
        assert!(spec.ranges.is_empty());
        let agg = parsed(body).expect("parses").remove(0);
        let failure = super::range_collect::check_geo_ranges(&agg).expect_err("refused");
        assert_eq!(failure.status, 400);
        assert_eq!(
            failure.failure.reason,
            "No [ranges] specified for the [d] aggregation"
        );
    }
}

#[test]
fn refusals_read_as_opensearch_words_them() {
    let cases = [
        (
            format!(r#"{{"origin":"0,0",{RANGES}}}"#),
            "Required one of fields [field, script], but none were specified. ",
        ),
        (
            format!(r#"{{"field":"p",{RANGES}}}"#),
            "Aggregation [d] must define an [origin].",
        ),
        (
            format!(r#"{{"field":"p","origin":"0,0","nope":1,{RANGES}}}"#),
            "[geo_distance] unknown field [nope]",
        ),
        (
            format!(r#"{{"field":"p","origin":"0,0","unit":"nope",{RANGES}}}"#),
            "[geo_distance] failed to parse field [unit] | No distance unit match [nope]",
        ),
        (
            format!(r#"{{"field":"p","origin":"0,0","distance_type":"nope",{RANGES}}}"#),
            "[geo_distance] failed to parse field [distance_type] | No geo distance for [nope]",
        ),
        (
            format!(r#"{{"field":"p","origin":"nowhere",{RANGES}}}"#),
            "[geo_distance] failed to parse field [origin] | unsupported symbol [o] in geohash [nowhere]",
        ),
        (
            format!(r#"{{"field":"p","origin":"0,0","keyed":"x",{RANGES}}}"#),
            "[geo_distance] failed to parse field [keyed]",
        ),
        (
            format!(r#"{{"field":3,"origin":"0,0",{RANGES}}}"#),
            "[geo_distance] field doesn't support values of type: VALUE_NUMBER",
        ),
    ];
    for (body, expected) in cases {
        let got = parsed(&body).expect_err(&body);
        assert!(
            got.starts_with(expected) || got.contains(expected),
            "{body}: {got}"
        );
    }
}

#[test]
fn value_type_format_and_script_are_not_served() {
    for key in ["value_type", "format", "script"] {
        let got = parsed(&format!(
            r#"{{"field":"p","origin":"0,0","{key}":"x",{RANGES}}}"#
        ))
        .expect_err(key);
        assert!(got.contains("not supported by this node yet"), "{got}");
    }
}

#[test]
fn an_open_lower_end_is_written_as_zero_and_keyed_as_a_star() {
    let result = RangeResult {
        geo: true,
        buckets: vec![
            RangeBucket {
                key: None,
                from: f64::NEG_INFINITY,
                to: 500.0,
                doc_count: 5,
            },
            RangeBucket {
                key: None,
                from: 500.0,
                to: f64::INFINITY,
                doc_count: 2,
            },
        ],
        ..RangeResult::default()
    };
    let mut out = Vec::new();
    write_range(&mut out, Format::Raw, &result).expect("writes");
    assert_eq!(
        String::from_utf8(out).expect("utf-8"),
        r#""buckets":[{"key":"*-500.0","from":0.0,"to":500.0,"doc_count":5},{"key":"500.0-*","from":500.0,"doc_count":2}]"#
    );
}

#[test]
fn a_geo_metric_runs_under_a_geo_distance_and_a_terms() {
    let text = r#"{"aggs":{"d":{"geo_distance":{"field":"p","origin":"0,0","ranges":[{"to":1}]},
        "aggs":{"c":{"geo_centroid":{"field":"p"}}}}}}"#;
    assert!(parse_chunks([text.as_bytes()]).is_ok());
    let text =
        r#"{"aggs":{"d":{"min":{"field":"n"}, "aggs":{"c":{"geo_centroid":{"field":"p"}}}}}}"#;
    assert!(parse_chunks([text.as_bytes()]).is_err());
}
