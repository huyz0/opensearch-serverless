//! Parent pipelines inside an aggregation below the top level.
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use super::parent::apply_nested;
use super::{PipelineAgg, PipelineKind};
use crate::dsl::parse_chunks;

use super::parent_tests::parent;

fn at(host: &str, name: &str, kind: PipelineKind, path: &str) -> PipelineAgg {
    let mut p = parent(name, kind, path, false);
    p.host = Some(host.to_owned());
    p
}

/// `terms > date_histogram` rendered as the buckets a reduce writes.
const BODY: &str = r#"{"buckets":[{"key":"a","doc_count":3,"by_day":{"buckets":[{"key":1,"doc_count":1,"s":{"value":2.0}},{"key":2,"doc_count":2,"s":{"value":5.0}},{"key":3,"doc_count":2,"s":{"value":1.0}}]}},{"key":"b","doc_count":1,"by_day":{"buckets":[{"key":1,"doc_count":1,"s":{"value":4.0}},{"key":2,"doc_count":1,"s":{"value":6.0}}]}}]}"#;

fn run(pipes: &[PipelineAgg], body: &str, typed: bool) -> String {
    let refs: Vec<&PipelineAgg> = pipes.iter().collect();
    String::from_utf8(apply_nested(body.as_bytes(), &refs, typed).expect("applies")).expect("utf8")
}

#[test]
fn a_cumulative_sum_in_an_inner_histogram_runs_in_every_outer_bucket() {
    let pipes = [at("t>by_day", "cs", PipelineKind::CumulativeSum, "s")];
    let out = run(&pipes, BODY, false);
    // Each outer bucket accumulates on its own: a's 2, 7, 8 and b's 4, 10.
    for want in [
        r#""s":{"value":2.0},"cs":{"value":2.0}"#,
        r#""s":{"value":5.0},"cs":{"value":7.0}"#,
        r#""s":{"value":1.0},"cs":{"value":8.0}"#,
        r#""s":{"value":4.0},"cs":{"value":4.0}"#,
        r#""s":{"value":6.0},"cs":{"value":10.0}"#,
    ] {
        assert!(out.contains(want), "{want} in {out}");
    }
}

#[test]
fn typed_keys_find_the_inner_aggregation_by_its_name() {
    let body = BODY.replace("\"by_day\"", "\"date_histogram#by_day\"");
    let pipes = [at("t>by_day", "cs", PipelineKind::CumulativeSum, "s")];
    let out = run(&pipes, &body, true);
    assert!(out.contains(r#""simple_value#cs":{"value":10.0}"#), "{out}");
}

#[test]
fn the_innermost_pipelines_run_first_and_a_missing_host_changes_nothing() {
    let body = r#"{"buckets":[{"key":"a","doc_count":1,"m":{"buckets":[{"key":"x","doc_count":1,"d":{"buckets":[{"key":1,"doc_count":1,"s":{"value":1.0}},{"key":2,"doc_count":1,"s":{"value":3.0}}]}}]}}]}"#;
    let pipes = [
        at("t>m", "outer", PipelineKind::Derivative, "d"),
        at("t>m>d", "inner", PipelineKind::CumulativeSum, "s"),
        at("t>nowhere", "lost", PipelineKind::CumulativeSum, "s"),
    ];
    let out = run(&pipes, body, false);
    assert!(out.contains(r#""inner":{"value":4.0}"#), "{out}");
    assert!(!out.contains("lost"), "{out}");
}

#[test]
fn a_parent_pipeline_below_the_top_level_parses_with_its_host_path() {
    let body = r#"{"aggs":{"t":{"terms":{"field":"f"},"aggs":{"h":{"histogram":{"field":"n","interval":10},"aggs":{"s":{"sum":{"field":"n"}},"cs":{"cumulative_sum":{"buckets_path":"s"}}}}}}}}"#;
    let source = parse_chunks([body.as_bytes()]).expect("parses");
    let cs = source
        .pipelines
        .iter()
        .find(|p| p.name == "cs")
        .expect("kept");
    assert_eq!(cs.host.as_deref(), Some("t>h"));
    assert_eq!(cs.kind, PipelineKind::CumulativeSum);
}

fn sibling(host: &str, name: &str, kind: PipelineKind) -> PipelineAgg {
    let mut p = parent(name, kind, "by_day>s", false);
    p.agg = "by_day".to_owned();
    p.value = super::BucketValue::Sub {
        name: "s".to_owned(),
        metric: "value".to_owned(),
    };
    p.host = Some(host.to_owned());
    p
}

#[test]
fn a_sibling_pipeline_is_computed_in_every_bucket_of_its_host() {
    let pipes = [
        sibling("t", "total", PipelineKind::Sum),
        sibling("t", "best", PipelineKind::Max),
    ];
    let out = run(&pipes, BODY, false);
    // a: 2 + 5 + 1, b: 4 + 6; the best day of a is its second.
    assert!(out.contains(r#""total":{"value":8.0}"#), "{out}");
    assert!(out.contains(r#""total":{"value":10.0}"#), "{out}");
    assert!(
        out.contains(r#""best":{"value":5.0,"keys":["2"]}"#),
        "{out}"
    );
    let typed = run(
        &pipes,
        &BODY.replace("\"by_day\"", "\"date_histogram#by_day\""),
        true,
    );
    assert!(
        typed.contains(r#""simple_value#total":{"value":8.0}"#),
        "{typed}"
    );
    assert!(typed.contains(r#""bucket_metric_value#best":{"#), "{typed}");
}

#[test]
fn a_sibling_pipeline_below_the_top_level_parses_with_its_host() {
    let body = r#"{"aggs":{"t":{"terms":{"field":"f"},"aggs":{"h":{"histogram":{"field":"n","interval":10},"aggs":{"s":{"sum":{"field":"n"}}}},"total":{"sum_bucket":{"buckets_path":"h>s"}}}}}}"#;
    let source = parse_chunks([body.as_bytes()]).expect("parses");
    let total = source
        .pipelines
        .iter()
        .find(|p| p.name == "total")
        .expect("kept");
    assert_eq!(total.host.as_deref(), Some("t"));
    assert_eq!(total.agg, "h");
    // A path that names nothing in the bucket fails validation as at the top level.
    let bad = body.replace("h>s", "zz>s");
    let err = parse_chunks([bad.as_bytes()]).expect_err("refused");
    assert!(
        format!("{err:?}").contains("No aggregation found for path [zz>s]"),
        "{err:?}"
    );
}
