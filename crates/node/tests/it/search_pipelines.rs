//! docs/specs/pipeline-aggs-sibling: sibling pipeline aggregations over a REST search.

use crate::support::{request, start};

const PATH: &str = "/compat-paging-sort/_search";

fn post(query: &str, body: &str) -> (u16, String) {
    let node = start();
    let r = request(
        node.addr(),
        "POST",
        &format!("{PATH}?{query}"),
        Some(body.as_bytes()),
    );
    (r.status, r.text())
}

const SIBLING: &str = r#"{"size":0,"aggs":{"by":{"terms":{"field":"year"}},"most":{"max_bucket":{"buckets_path":"by>_count"}},"mean":{"avg_bucket":{"buckets_path":"by>_count"}}}}"#;

/// docs/specs/pipeline-aggs-sibling AC-10: a sibling pipeline aggregation
/// over a REST search, typed or not, and its validation failure.
#[test]
fn a_sibling_pipeline_aggregation_is_written_beside_the_aggregation_it_reads() {
    let (status, plain) = post("", SIBLING);
    assert_eq!(status, 200, "{plain}");
    assert!(plain.contains(r#""most":{"value":"#), "{plain}");
    assert!(plain.contains(r#""keys":["#), "{plain}");
    assert!(plain.contains(r#""mean":{"value":"#), "{plain}");
    let (status, typed) = post("typed_keys=true", SIBLING);
    assert_eq!(status, 200, "{typed}");
    assert!(typed.contains(r#""bucket_metric_value#most":{"#), "{typed}");
    assert!(typed.contains(r#""simple_value#mean":{"#), "{typed}");
    let bad = SIBLING.replace("by>_count", "nope>_count");
    let (status, text) = post("", &bad);
    assert_eq!(status, 400, "{text}");
    assert!(
        text.contains("Validation Failed: 1: No aggregation found for path [nope>_count];"),
        "{text}"
    );
}

const PARENT: &str = r#"{"size":0,"aggs":{"h":{"histogram":{"field":"year","interval":10},"aggs":{"s":{"sum":{"field":"year"}},"d":{"derivative":{"buckets_path":"s"}},"c":{"cumulative_sum":{"buckets_path":"_count"}}}}}}"#;

/// docs/specs/pipeline-aggs-parent AC-10: parent pipeline aggregations inside
/// a histogram over a REST search, typed or not, trimmed by a `bucket_sort`,
/// and the validation failure of one with nothing to read.
#[test]
fn a_parent_pipeline_aggregation_works_on_the_buckets_that_hold_it() {
    let (status, plain) = post("", PARENT);
    assert_eq!(status, 200, "{plain}");
    assert!(plain.contains(r#""d":{"value":"#), "{plain}");
    assert!(plain.contains(r#""c":{"value":"#), "{plain}");
    let (status, typed) = post("typed_keys=true", PARENT);
    assert_eq!(status, 200, "{typed}");
    assert!(typed.contains(r#""derivative#d":{"value":"#), "{typed}");
    assert!(typed.contains(r#""simple_value#c":{"value":"#), "{typed}");
    let sorted = PARENT.replace(
        r#""c":{"cumulative_sum":{"buckets_path":"_count"}}"#,
        r#""top":{"bucket_sort":{"sort":[{"_count":"desc"}],"size":1}}"#,
    );
    let (status, text) = post("", &sorted);
    assert_eq!(status, 200, "{text}");
    assert_eq!(text.matches(r#""doc_count":"#).count(), 1, "{text}");
    let per_second = PARENT.replace(r#""buckets_path":"s""#, r#""buckets_path":"s","unit":"1s""#);
    let (status, text) = post("", &per_second);
    assert_eq!(status, 200, "{text}");
    assert!(text.contains(r#","normalized_value":"#), "{text}");
    let bad = PARENT.replace(r#""buckets_path":"s""#, r#""buckets_path":"nope""#);
    let (status, text) = post("", &bad);
    assert_eq!(status, 400, "{text}");
    assert!(
        text.contains("Validation Failed: 1: No aggregation found for path [nope];"),
        "{text}"
    );
}

const NESTED: &str = r#"{"size":0,"aggs":{"outer":{"histogram":{"field":"year","interval":100},"aggs":{"inner":{"histogram":{"field":"year","interval":10},"aggs":{"s":{"sum":{"field":"year"}},"c":{"cumulative_sum":{"buckets_path":"_count"}}}}}}}}"#;

/// docs/specs/nested-pipeline-aggs: a parent pipeline in a histogram nested
/// in another bucket aggregation runs in every outer bucket.
#[test]
fn a_parent_pipeline_in_a_nested_histogram_runs_in_each_outer_bucket() {
    let (status, plain) = post("", NESTED);
    assert_eq!(status, 200, "{plain}");
    assert!(plain.contains(r#""c":{"value":"#), "{plain}");
    let (status, typed) = post("typed_keys=true", NESTED);
    assert_eq!(status, 200, "{typed}");
    assert!(typed.contains(r#""simple_value#c":{"value":"#), "{typed}");
    // The cumulative count in the last inner bucket of an outer bucket is the outer bucket's own count.
    let tree: serde_json::Value = serde_json::from_str(&plain).expect("json");
    for outer in tree["aggregations"]["outer"]["buckets"]
        .as_array()
        .expect("buckets")
    {
        let inner = outer["inner"]["buckets"].as_array().expect("inner");
        let last = inner.last().expect("one bucket");
        assert_eq!(
            last["c"]["value"].as_f64(),
            outer["doc_count"].as_f64(),
            "{outer}"
        );
    }
}

const NESTED_SIBLING: &str = r#"{"size":0,"aggs":{"outer":{"histogram":{"field":"year","interval":100},"aggs":{"inner":{"histogram":{"field":"year","interval":10}},"most":{"max_bucket":{"buckets_path":"inner>_count"}}}}}}"#;

/// A sibling pipeline in a bucket reads the sub-aggregation beside it in that
/// bucket and writes its result there.
#[test]
fn a_sibling_pipeline_in_a_bucket_is_written_in_each_bucket() {
    let (status, plain) = post("", NESTED_SIBLING);
    assert_eq!(status, 200, "{plain}");
    let tree: serde_json::Value = serde_json::from_str(&plain).expect("json");
    for outer in tree["aggregations"]["outer"]["buckets"]
        .as_array()
        .expect("buckets")
    {
        let best = outer["inner"]["buckets"]
            .as_array()
            .expect("inner")
            .iter()
            .filter_map(|b| b["doc_count"].as_f64())
            .fold(f64::MIN, f64::max);
        assert_eq!(outer["most"]["value"].as_f64(), Some(best), "{outer}");
    }
    let (status, typed) = post("typed_keys=true", NESTED_SIBLING);
    assert_eq!(status, 200, "{typed}");
    assert!(
        typed.contains(r#""bucket_metric_value#most":{"value":"#),
        "{typed}"
    );
    let bad = NESTED_SIBLING.replace("inner>_count", "nope>_count");
    let (status, text) = post("", &bad);
    assert_eq!(status, 400, "{text}");
}

const SERIAL: &str = r#"{"size":0,"aggs":{"h":{"histogram":{"field":"year","interval":10},"aggs":{"s":{"sum":{"field":"year"}},"sd":{"serial_diff":{"buckets_path":"s","lag":1}}}}}}"#;

/// docs/specs/pipeline-aggs-serial-diff AC-6: a `serial_diff` inside a
/// histogram over a REST search, typed or not, and its refusals.
#[test]
fn a_serial_diff_works_on_the_buckets_that_hold_it() {
    let (status, plain) = post("", SERIAL);
    assert_eq!(status, 200, "{plain}");
    assert!(plain.contains(r#""sd":{"value":"#), "{plain}");
    let (status, typed) = post("typed_keys=true", SERIAL);
    assert_eq!(status, 200, "{typed}");
    assert!(typed.contains(r#""simple_value#sd":{"value":"#), "{typed}");
    let (status, text) = post("", &SERIAL.replace(r#""lag":1"#, r#""lag":0"#));
    assert_eq!(status, 400, "{text}");
    assert!(
        text.contains("Lag must be a positive, non-zero integer."),
        "{text}"
    );
    let (status, text) = post(
        "",
        &SERIAL.replace(r#""lag":1"#, r#""lag":1,"format":"0.0""#),
    );
    assert_eq!(status, 400, "{text}");
    assert!(text.contains("not supported by this node yet"), "{text}");
}

const ADJACENCY: &str = r#"{"size":0,"aggs":{"adj":{"adjacency_matrix":{"filters":{"all":{"match_all":{}},"none":{"term":{"year":-1}}}}}}}"#;

/// docs/specs/adjacency-matrix-agg AC-6: an `adjacency_matrix` over a REST
/// search, typed or not, and its refusals.
#[test]
fn an_adjacency_matrix_counts_each_filter_and_each_pair() {
    let (status, plain) = post("", ADJACENCY);
    assert_eq!(status, 200, "{plain}");
    assert!(
        plain.contains(r#""adj":{"buckets":[{"key":"all","doc_count":"#),
        "{plain}"
    );
    assert!(!plain.contains(r#""key":"none""#), "{plain}");
    let (status, typed) = post("typed_keys=true", ADJACENCY);
    assert_eq!(status, 200, "{typed}");
    assert!(
        typed.contains(r#""adjacency_matrix#adj":{"buckets":["#),
        "{typed}"
    );
    let (status, text) = post(
        "",
        &ADJACENCY.replace(r#""filters":{"all""#, r#""filters":[],"x":{"all""#),
    );
    assert_eq!(status, 400, "{text}");
}

const SPREAD: &str = r#"{"size":0,"aggs":{"by":{"terms":{"field":"year"}},"pct":{"percentiles_bucket":{"buckets_path":"by>_count","percents":[50,99]}},"ext":{"extended_stats_bucket":{"buckets_path":"by>_count","sigma":3}}}}"#;

/// docs/specs/pipeline-aggs-bucket-stats AC-5: `percentiles_bucket` and
/// `extended_stats_bucket` over a REST search, typed or not, and a percent
/// out of range refused.
#[test]
fn percentiles_and_extended_stats_buckets_are_written_beside_the_terms() {
    let (status, plain) = post("", SPREAD);
    assert_eq!(status, 200, "{plain}");
    assert!(plain.contains(r#""pct":{"values":{"50.0":"#), "{plain}");
    assert!(plain.contains(r#","99.0":"#), "{plain}");
    assert!(plain.contains(r#""ext":{"count":"#), "{plain}");
    assert!(
        plain.contains(r#""std_deviation_bounds":{"upper":"#),
        "{plain}"
    );
    let (status, typed) = post("typed_keys=true", SPREAD);
    assert_eq!(status, 200, "{typed}");
    assert!(typed.contains(r#""percentiles_bucket#pct":{"#), "{typed}");
    assert!(
        typed.contains(r#""extended_stats_bucket#ext":{"#),
        "{typed}"
    );
    let bad = SPREAD.replace("[50,99]", "[50,101]");
    let (status, text) = post("", &bad);
    assert_eq!(status, 400, "{text}");
    assert!(
        text.contains("percents must only contain non-null doubles from 0.0-100.0 inclusive"),
        "{text}"
    );
}

const MAD: &str = r#"{"size":0,"aggs":{"spread":{"median_absolute_deviation":{"field":"year"}}}}"#;

/// The index's `year` values, from its hits.
fn years() -> Vec<f64> {
    let (status, text) = post("", r#"{"size":10000,"sort":["_doc"],"_source":["year"]}"#);
    assert_eq!(status, 200, "{text}");
    let v: serde_json::Value = serde_json::from_str(&text).expect("json");
    v["hits"]["hits"]
        .as_array()
        .expect("hits")
        .iter()
        .filter_map(|h| h["_source"]["year"].as_f64())
        .collect()
}

/// docs/specs/median-absolute-deviation-agg AC-5: a
/// `median_absolute_deviation` over a numeric field gives the value of the
/// field's values at the default compression, typed or not; a `compression`
/// of 0 is refused, and so is one under a bucket aggregation.
#[test]
fn a_median_absolute_deviation_answers_over_a_numeric_field() {
    use oss_reader::aggs::metric::mad::median_absolute_deviation;
    use oss_reader::aggs::metric::tdigest::Digest;
    let values = years();
    assert!(values.len() > 2, "{values:?}");
    let mut digest = Digest::new(1000.0);
    for v in &values {
        digest.add(*v);
    }
    digest.settle();
    let expected = median_absolute_deviation(&digest);
    let (status, plain) = post("", MAD);
    assert_eq!(status, 200, "{plain}");
    let v: serde_json::Value = serde_json::from_str(&plain).expect("json");
    assert_eq!(
        v["aggregations"]["spread"]["value"].as_f64(),
        Some(expected),
        "{plain}"
    );
    let (status, typed) = post("typed_keys=true", MAD);
    assert_eq!(status, 200, "{typed}");
    assert!(
        typed.contains(r#""median_absolute_deviation#spread":{"value":"#),
        "{typed}"
    );
    let bad = MAD.replace(r#""field":"year""#, r#""field":"year","compression":0"#);
    let (status, text) = post("", &bad);
    assert_eq!(status, 400, "{text}");
    assert!(
        text.contains("[compression] must be greater than 0. Found [0.0] in [spread]"),
        "{text}"
    );
    // Under a bucket, each bucket answers its own: one year has no spread.
    let nested = r#"{"size":0,"aggs":{"by":{"terms":{"field":"year"},"aggs":{"spread":{"median_absolute_deviation":{"field":"year"}}}}}}"#;
    let (status, text) = post("", nested);
    assert_eq!(status, 200, "{text}");
    assert!(text.contains(r#""spread":{"value":0.0}"#), "{text}");
}

// docs/specs/sketch-sub-aggs AC-5: sketches whose buckets' worst case does
// not fit the query pool are refused before the search; the same request at
// the default precision is served.
#[test]
fn sketches_under_buckets_that_do_not_fit_are_refused() {
    // The index holds five years: at the largest compression each bucket's
    // digests take about 4 MB, past the test node's 16 MB.
    let big = r#"{"size":0,"aggs":{"by":{"terms":{"field":"year"},"aggs":{"c":{"percentiles":{"field":"year","percents":[50],"tdigest":{"compression":10000}}}}}}}"#;
    let (status, text) = post("", big);
    assert_eq!(status, 429, "{text}");
    assert!(text.contains("circuit_breaking_exception"), "{text}");
    let small = big.replace(r#","tdigest":{"compression":10000}"#, "");
    let (status, text) = post("", &small);
    assert_eq!(status, 200, "{text}");
    assert!(text.contains(r#""c":{"values":{"50.0":2002.0}}"#), "{text}");
}
