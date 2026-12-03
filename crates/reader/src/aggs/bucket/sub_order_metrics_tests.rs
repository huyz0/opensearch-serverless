//! A `terms` ordered by a multi-value or sketch metric
//! (docs/specs/order-by-metric-keys): `"1.50"` of a `percentiles`,
//! `"1.std_deviation"` of an `extended_stats`, a `cardinality`, as
//! Dashboards orders by a Median, a Standard Deviation or a Unique Count.
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

// ARITH: offsets into a short answer; an overflow panics the test, which
// fails it as it should.
#![allow(clippy::arithmetic_side_effects)]

use lucene_analysis::Analyzer;
use oss_testkit::index::Spec;

use crate::OpenShard;
use crate::aggs::metric::collect::tests::shard_of;
use crate::aggs::metric::write_aggregations;
use crate::dsl::parse_chunks;
use crate::search::{ShardError, search};

fn run(shard: &OpenShard<oss_blob::Emulator>, aggs: &str) -> Result<String, ShardError> {
    let body = format!(r#"{{"size":0,"aggs":{aggs}}}"#);
    let source = parse_chunks([body.as_bytes()]).expect("parses");
    let parts = search(shard, "idx", &source, &Analyzer::standard(None))?;
    let mut out = Vec::new();
    write_aggregations(&mut out, &parts.aggregations).expect("writes");
    Ok(String::from_utf8(out).expect("utf-8"))
}

/// Each bucket's key and the number after `marker` in it, in answer order.
fn ranked(answer: &str, marker: &str) -> Vec<(String, f64)> {
    answer
        .split(r#"{"key":""#)
        .skip(1)
        .map(|bucket| {
            let key = bucket[..bucket.find('"').expect("key")].to_owned();
            let at = bucket.find(marker).expect(marker) + marker.len();
            let number: String = bucket[at..]
                .chars()
                .take_while(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | 'E'))
                .collect();
            (key, number.parse().expect("a number"))
        })
        .collect()
}

/// Whether `buckets` are in `ascending` order of their value, ties by key.
fn in_order(buckets: &[(String, f64)], ascending: bool) -> bool {
    buckets.windows(2).all(|w| {
        let (a, b) = (&w[0], &w[1]);
        let by_value = if ascending { a.1 < b.1 } else { a.1 > b.1 };
        by_value || (a.1 == b.1 && a.0 < b.0)
    })
}

// AC-1
#[test]
fn a_terms_orders_by_a_multi_value_or_sketch_metric() {
    // `n` is 0 to 199 over 16 tags: each holds every 16th value from its own
    // start, so their medians, spreads and counts differ.
    let shard = shard_of(Spec::new("order-keys", 200).segments_of(50));
    for (sub, order, marker, ascending) in [
        (
            r#"{"percentiles":{"field":"n","percents":[50]}}"#,
            "1.50",
            r#""50.0":"#,
            false,
        ),
        (
            r#"{"percentiles":{"field":"n"}}"#,
            "1.99",
            r#""99.0":"#,
            true,
        ),
        (
            r#"{"percentile_ranks":{"field":"n","values":[100]}}"#,
            "1.100",
            r#""100.0":"#,
            true,
        ),
        (
            r#"{"extended_stats":{"field":"n"}}"#,
            "1.std_deviation",
            r#""std_deviation":"#,
            false,
        ),
        (
            r#"{"extended_stats":{"field":"n","sigma":3}}"#,
            "1.std_upper",
            r#""upper":"#,
            true,
        ),
        (
            r#"{"extended_stats":{"field":"n"}}"#,
            "1.variance_sampling",
            r#""variance_sampling":"#,
            false,
        ),
        (
            r#"{"cardinality":{"field":"n"}}"#,
            "1",
            r#""value":"#,
            false,
        ),
        (
            r#"{"median_absolute_deviation":{"field":"n"}}"#,
            "1.value",
            r#""value":"#,
            true,
        ),
    ] {
        let dir = if ascending { "asc" } else { "desc" };
        let answer = run(
            &shard,
            &format!(
                r#"{{"t":{{"terms":{{"field":"tag","size":16,"order":{{"{order}":"{dir}"}}}},"aggs":{{"1":{sub}}}}}}}"#
            ),
        )
        .expect("searches");
        let buckets = ranked(&answer, marker);
        assert_eq!(buckets.len(), 16, "{order}: {answer}");
        assert!(in_order(&buckets, ascending), "{order}: {buckets:?}");
        // Every tag's values are evenly spaced 16 apart: their deviations are equal.
        if order != "1.value" {
            assert!(
                buckets.iter().any(|b| b.1 != buckets[0].1),
                "{order}: all equal: {buckets:?}"
            );
        }
    }
}

// AC-2
#[test]
fn an_unknown_metric_name_is_refused_as_stock_refuses_it() {
    let shard = shard_of(Spec::new("order-refused", 50));
    for (sub, order, reason) in [
        (
            r#"{"percentiles":{"field":"n","percents":[50]}}"#,
            "1.75",
            "Unknown metric name [75] on multi-value metrics aggregation [1]",
        ),
        (
            r#"{"percentiles":{"field":"n"}}"#,
            "1",
            "When ordering on a multi-value metrics aggregation a metric name must be specified.",
        ),
        (
            r#"{"extended_stats":{"field":"n"}}"#,
            "1.median",
            "Unknown metric name [median] on multi-value metrics aggregation [1]",
        ),
        (
            r#"{"cardinality":{"field":"n"}}"#,
            "1.count",
            "Ordering on a single-value metrics aggregation can only be done on its value.",
        ),
    ] {
        let failure = run(
            &shard,
            &format!(
                r#"{{"t":{{"terms":{{"field":"tag","order":{{"{order}":"desc"}}}},"aggs":{{"1":{sub}}}}}}}"#
            ),
        )
        .expect_err("refused")
        .failure;
        assert!(
            failure.reason.starts_with(&format!(
                "Invalid aggregation order path [{order}]. {reason}"
            )),
            "{order}: {}",
            failure.reason
        );
    }
}
