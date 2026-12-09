//! docs/specs/ppl-span: `stats ... by span(field, n)` buckets a number. Provisional
//! (hand-written); the rows are held by `recorded_ppl.rs`.

mod common;

use oss_query::{Limits, parse_ppl, plan};
use serde_json::{Value, json};

fn planned(q: &str) -> Result<oss_query::Plan, oss_query::Error> {
    plan(&parse_ppl(q, &Limits::default())?, &common::mapping(), 200)
}

#[test]
fn a_span_is_a_histogram_source_named_as_the_plugin_names_it() {
    let p = planned("source=t | stats count() by span(age, 10), city").unwrap();
    let src = &p.body()["aggregations"]["composite_buckets"]["composite"]["sources"];
    assert_eq!(src[0]["span(age,10)"]["histogram"]["interval"], 10);
    assert_eq!(src[0]["span(age,10)"]["histogram"]["field"], "age");
    assert_eq!(src[0]["span(age,10)"]["histogram"]["missing_bucket"], true);
    assert!(src[1]["city"]["terms"].is_object());
    let answer = json!({"aggregations": {"composite_buckets": {"buckets": [
        {"key": {"span(age,10)": 30.0, "city": "x"}, "doc_count": 2, "count(*)": {"value": 2}},
        {"key": {"span(age,10)": null, "city": "y"}, "doc_count": 1, "count(*)": {"value": 1}}]}}});
    assert_eq!(
        oss_query::rows(&p, &answer).unwrap(),
        vec![
            vec![json!(2), json!(30), json!("x")],
            vec![json!(1), Value::Null, json!("y")]
        ]
    );
}

#[test]
fn a_span_that_is_not_a_plain_number_width_over_a_number_is_a_400() {
    for q in [
        "source=t | stats count() by span(age, 0)",
        "source=t | stats count() by span(age, 2.5)",
        "source=t | stats count() by span(age, 1y)",
        "source=t | stats count() by span(city, 10)",
        "source=t | stats count() by span(nope, 10)",
        "source=t | stats count() by span(age 10)",
    ] {
        let err = planned(q).map(|_| ()).unwrap_err();
        assert_eq!(err.status(), 400, "{q}");
    }
}
