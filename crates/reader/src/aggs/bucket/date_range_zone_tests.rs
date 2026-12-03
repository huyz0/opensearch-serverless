//! A `date_range`'s `time_zone` (docs/specs/date-range-time-zone): its text
//! bounds and date math are read in the zone, and its bounds and keys are
//! printed in it, as Dashboards sends a Date Range split.
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

// ARITH: test sizes are small constants; an overflow panics the test, which
// fails it as it should.
#![allow(clippy::arithmetic_side_effects, clippy::cast_precision_loss)]

use crate::aggs::bucket::range::RangeSpec;
use crate::aggs::bucket::range_collect::from_counts;
use crate::aggs::bucket::range_render::write_range;
use crate::aggs::partial::Format;
use crate::dsl::parse_chunks;

const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;
/// 2020-01-01T00:00:00Z.
const NEW_YEAR: i64 = 1_577_836_800_000;

fn spec(body: &str, now: Option<i64>) -> RangeSpec {
    let body = format!(r#"{{"aggs":{{"d":{{"date_range":{body}}}}}}}"#);
    let mut source = parse_chunks([body.as_bytes()]).expect("parses");
    if let Some(now) = now {
        source.set_now(now);
    }
    *source.aggs.remove(0).range.expect("a range")
}

fn bounds(spec: &RangeSpec) -> Vec<(f64, f64)> {
    spec.ranges.iter().map(|r| (r.from, r.to)).collect()
}

fn written(spec: &RangeSpec) -> String {
    let mut out = Vec::new();
    write_range(&mut out, Format::Date, &from_counts(spec, &[1, 2])).expect("writes");
    String::from_utf8(out).expect("utf-8")
}

// AC-1
#[test]
fn a_text_bound_is_read_in_the_zone_wherever_the_zone_is_given() {
    let want = vec![((NEW_YEAR - HOUR) as f64, (NEW_YEAR + DAY - HOUR) as f64)];
    for body in [
        r#"{"field":"n","time_zone":"Europe/Paris","ranges":[{"from":"2020-01-01","to":"2020-01-02"}]}"#,
        r#"{"field":"n","ranges":[{"from":"2020-01-01","to":"2020-01-02"}],"time_zone":"Europe/Paris"}"#,
        r#"{"field":"n","ranges":[{"from":"2020-01-01","to":"2020-01-02"}],"time_zone":"+01:00"}"#,
        r#"{"field":"n","ranges":[{"from":"2020-01-01","to":"2020-01-02"}],"time_zone":1}"#,
    ] {
        assert_eq!(bounds(&spec(body, None)), want, "{body}");
    }
    // A bound with a zone of its own keeps it, and a number is an instant.
    assert_eq!(
        bounds(&spec(
            r#"{"field":"n","time_zone":"Europe/Paris","ranges":[{"from":"2020-01-01T00:00:00Z","to":5}]}"#,
            None
        )),
        vec![(NEW_YEAR as f64, 5.0)]
    );
}

// AC-2
#[test]
fn date_math_rounds_on_the_zones_calendar() {
    // 2020-01-01T03:00Z is 08:30 in Kolkata: its day began at 2019-12-31T18:30Z.
    let now = NEW_YEAR + 3 * HOUR;
    let kolkata_day = NEW_YEAR - 5 * HOUR - HOUR / 2;
    assert_eq!(
        bounds(&spec(
            r#"{"field":"n","time_zone":"Asia/Kolkata","ranges":[{"from":"now/d","to":"now"}]}"#,
            Some(now)
        )),
        vec![(kolkata_day as f64, now as f64)]
    );
    // In UTC, the day began at midnight.
    assert_eq!(
        bounds(&spec(
            r#"{"field":"n","ranges":[{"from":"now/d","to":"now"}]}"#,
            Some(now)
        )),
        vec![(NEW_YEAR as f64, now as f64)]
    );
}

// AC-3
#[test]
fn bounds_and_keys_are_printed_in_the_zone() {
    let body = r#"{"field":"n","time_zone":"Europe/Paris","ranges":[{"from":"2020-01-01","to":"2020-07-01"},{"from":"2020-07-01"}]}"#;
    // Paris is an hour ahead in winter and two in summer.
    assert_eq!(
        written(&spec(body, None)),
        r#""buckets":[{"key":"2020-01-01T00:00:00.000+01:00-2020-07-01T00:00:00.000+02:00","from":1.5778332E12,"from_as_string":"2020-01-01T00:00:00.000+01:00","to":1.5935544E12,"to_as_string":"2020-07-01T00:00:00.000+02:00","doc_count":1},{"key":"2020-07-01T00:00:00.000+02:00-*","from":1.5935544E12,"from_as_string":"2020-07-01T00:00:00.000+02:00","doc_count":2}]"#
    );
    // A `format` prints in the zone too: in UTC the first bound is the
    // evening of 2019-12-31.
    let formatted = r#"{"field":"n","time_zone":"+05:00","format":"yyyy-MM-dd","ranges":[{"from":"2020-01-01"},{"to":0}]}"#;
    let answer = written(&spec(formatted, None));
    assert!(
        answer.contains(r#""from_as_string":"2020-01-01""#),
        "{answer}"
    );
    assert!(
        answer.contains(r#""to_as_string":"1970-01-01""#),
        "{answer}"
    );
}

// AC-4
#[test]
fn a_zone_this_node_cannot_read_is_refused() {
    for zone in [r#""Mars/Olympus""#, "19"] {
        let body = format!(
            r#"{{"aggs":{{"d":{{"date_range":{{"field":"n","time_zone":{zone},"ranges":[{{"to":1}}]}}}}}}}}"#
        );
        let failure = parse_chunks([body.as_bytes()])
            .expect_err("refused")
            .into_failure();
        assert!(
            failure
                .reason
                .contains("the [date_range] aggregation's time zone"),
            "{zone}: {}",
            failure.reason
        );
    }
}
