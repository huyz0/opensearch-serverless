//! docs/specs/ppl-dedup AC-2 and AC-3.

#![allow(clippy::disallowed_methods)]

use oss_query::{Limits, Mapping, parse_ppl, plan};
use serde_json::json;

fn mapping() -> Mapping {
    Mapping::from_json(&json!({"properties": {
        "name": {"type": "keyword"}, "age": {"type": "integer"}, "city": {"type": "keyword"}}}))
    .unwrap()
}

fn planned(ppl: &str) -> Result<oss_query::Plan, oss_query::Error> {
    plan(&parse_ppl(ppl, &Limits::default())?, &mapping(), 200)
}

// AC-2
#[test]
fn a_dedup_is_a_composite_with_one_top_hit_and_no_script() {
    let p = planned("source=t | dedup city | fields city, name").unwrap();
    let body = p.body();
    assert_eq!(body["size"], 0);
    let agg = &body["aggregations"]["composite_buckets"];
    let src = &agg["composite"]["sources"][0];
    let terms = src.as_object().unwrap().values().next().unwrap();
    assert_eq!(terms["terms"]["field"], "city");
    assert_eq!(terms["terms"]["missing_bucket"], false);
    let top = &agg["aggregations"]["dedup"]["top_hits"];
    assert_eq!(top["size"], 1);
    assert_eq!(top["_source"]["includes"], json!(["name"]));
    assert!(!body.to_string().contains("script"));
}

// AC-3
#[test]
fn the_unsupported_shapes_are_refused() {
    for q in [
        "source=t | dedup 2 city",
        "source=t | dedup city, name",
        "source=t | dedup city keepempty=true",
        "source=t | dedup city | where age > 1",
        "source=t | dedup city | sort age",
        "source=t | dedup city | stats count()",
        "source=t | where age > 1 | dedup city | eval x = age + 1",
    ] {
        assert!(planned(q).is_err(), "{q}");
    }
}

// AC-3: the parser itself refuses, so the planner never sees these.
#[test]
fn the_parser_refuses_a_second_field_and_trailing_text() {
    for q in [
        "source=t | dedup city, name",
        "source=t | dedup city name",
        "source=t | dedup city = 1",
        "source=t | dedup city keepempty=true",
    ] {
        assert!(parse_ppl(q, &Limits::default()).is_err(), "{q}");
    }
}

#[test]
fn a_dedup_may_end_the_pipeline_or_be_followed_by_fields() {
    for q in [
        "source=t | dedup city",
        "source=t | dedup city | fields city",
    ] {
        assert!(parse_ppl(q, &Limits::default()).is_ok(), "{q}");
    }
}

#[test]
fn a_dedup_after_stats_is_refused_by_name() {
    for q in [
        "source=t | stats count() by city | dedup city",
        "source=t | stats count() as c | where c > 1 | dedup c",
    ] {
        let err = planned(q).expect_err(q);
        assert!(
            err.to_json().to_string().contains("stats and dedup"),
            "{q}: {err:?}"
        );
    }
}
