//! Parent pipeline aggregations' paths and sorts checked against the
//! aggregation that holds them, and refused beside the aggregations.
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use super::PipelineKind;
use crate::dsl::parse_chunks;

/// A `histogram` holding a `stats`, a `min` and a `terms`, then `pipes`.
fn under_histogram(pipes: &str) -> String {
    format!(
        r#"{{"aggs":{{"h":{{"histogram":{{"field":"n","interval":10}},"aggs":{{"s":{{"stats":{{"field":"n"}}}},"m":{{"min":{{"field":"n"}}}},"t":{{"terms":{{"field":"f"}}}}{pipes}}}}}}}}}"#
    )
}

fn reason(body: &str) -> String {
    parse_chunks([body.as_bytes()])
        .expect_err("refused")
        .into_failure()
        .reason
        .clone()
}

fn yet(what: &str) -> String {
    format!("{what} is not supported by this node yet")
}

#[test]
fn a_derivative_reads_its_gap_policy_and_unit() {
    for body in [
        r#","d":{"derivative":{"buckets_path":"_count","gap_policy":"skip"}}"#,
        r#","d":{"derivative":{"buckets_path":"_count","unit":"1s"}}"#,
        r#","d":{"derivative":{"buckets_path":"_count","unit":"second"}}"#,
    ] {
        let source = parse_chunks([under_histogram(body).as_bytes()]).expect("parses");
        let p = &source.pipelines[0];
        assert_eq!(
            (p.kind, p.insert_zeros, p.host.as_deref()),
            (PipelineKind::Derivative, false, Some("h")),
            "{body}"
        );
    }
}

#[test]
fn a_derivative_path_must_name_a_metric_beside_it() {
    let derivative = |path: &str| {
        under_histogram(&format!(
            r#","d":{{"derivative":{{"buckets_path":"{path}"}}}}"#
        ))
    };
    assert_eq!(
        reason(&derivative("m>x")),
        "Validation Failed: 1: No aggregation [x] found for path [m>x];"
    );
    assert_eq!(
        reason(&derivative("zz")),
        "Validation Failed: 1: No aggregation found for path [zz];"
    );
    assert_eq!(
        reason(&derivative("d")),
        "Validation Failed: 1: Cyclical dependency found with pipeline aggregator [d];"
    );
    for path in ["t>_count", "s.nope"] {
        assert_eq!(
            reason(&derivative(path)),
            yet(&format!(
                "the [buckets_path] [{path}] of the aggregation [d]"
            ))
        );
    }
}

#[test]
fn a_bucket_sort_sorts_by_a_metric_it_can_read() {
    let sort = |field: &str| {
        under_histogram(&format!(
            r#","b":{{"bucket_sort":{{"sort":[{{"{field}":"desc"}}]}}}}"#
        ))
    };
    let source = parse_chunks([sort("s.avg").as_bytes()]).expect("parses");
    assert_eq!(
        (
            source.pipelines[0].kind,
            source.pipelines[0].host.as_deref()
        ),
        (PipelineKind::BucketSort, Some("h"))
    );
    assert_eq!(
        reason(&sort("zz.avg")),
        "Validation Failed: 1: No aggregation found for path [zz.avg];"
    );
    let under_filter =
        r#"{"aggs":{"f":{"filter":{"match_all":{}},"aggs":{"b":{"bucket_sort":{"size":1}}}}}}"#;
    assert_eq!(
        reason(under_filter),
        yet("a [bucket_sort] aggregation under a [filter] aggregation")
    );
}

#[test]
fn a_bucket_sort_beside_the_aggregations_names_the_path_it_sorts_by() {
    let top = |field: &str| {
        format!(r#"{{"aggs":{{"b":{{"bucket_sort":{{"sort":[{{"{field}":"desc"}}]}}}}}}}}"#)
    };
    for path in ["s.avg", "s", "_count", "_key"] {
        assert_eq!(
            reason(&top(path)),
            format!("Validation Failed: 1: No aggregation found for path [{path}];")
        );
    }
    assert_eq!(
        reason(&top("a>b")),
        yet("the sort path [a>b] of the [bucket_sort] aggregation [b]")
    );
}
