//! docs/specs/ppl-percentile: `percentile(field, p)` in PPL `stats`. Provisional
//! (hand-written); the rows are held by `recorded_ppl.rs`.

use crate::common;

use oss_query::{Limits, parse, parse_ppl, plan, rows};
use serde_json::json;

fn planned(q: &str) -> Result<oss_query::Plan, oss_query::Error> {
    plan(&parse_ppl(q, &Limits::default())?, &common::mapping(), 200)
}

#[test]
fn a_percentile_lowers_to_one_keyed_percent_and_reads_it_back_by_value() {
    let p = planned("source=t | stats percentile(age, 90), percentile_approx(age, 50.5) by city")
        .unwrap();
    let aggs = &p.body()["aggregations"]["composite_buckets"]["aggregations"];
    assert_eq!(
        aggs["percentile(age, 90)"]["percentiles"]["percents"],
        json!([90.0])
    );
    assert_eq!(aggs["percentile(age, 90)"]["percentiles"]["field"], "age");
    assert_eq!(
        aggs["percentile_approx(age, 50.5)"]["percentiles"]["percents"],
        json!([50.5])
    );
    let answer = json!({"aggregations": {"composite_buckets": {"buckets": [
        {"key": {"city": "x"}, "doc_count": 3,
         "percentile(age, 90)": {"values": {"90.0": 41.7}},
         "percentile_approx(age, 50.5)": {"values": {"50.5": 35.15}}},
        {"key": {"city": "z"}, "doc_count": 1,
         "percentile(age, 90)": {"values": {"90.0": null}},
         "percentile_approx(age, 50.5)": {"values": {}}}]}}});
    assert_eq!(
        oss_query::rows(&p, &answer).unwrap(),
        vec![
            vec![json!(41), json!(35), json!("x")],
            vec![json!(0), json!(0), json!("z")]
        ]
    );
}

#[test]
fn an_empty_double_percentile_is_a_double_zero() {
    let p = planned("source=t | stats percentile(balance, 25)").unwrap();
    let answer = json!({"aggregations": {"percentile(balance, 25)": {"values": {"25.0": null}}}});
    let r = rows(&p, &answer).unwrap();
    assert_eq!(r[0][0].to_string(), "0.0");
}

#[test]
fn a_percentile_that_is_out_of_range_or_not_a_number_field_is_a_400() {
    for q in [
        "source=t | stats percentile(age, 101)",
        "source=t | stats percentile(age, 0 - 1)",
        "source=t | stats percentile(city, 50)",
        "source=t | stats percentile(age)",
        "source=t | stats percentile(age, age)",
    ] {
        assert_eq!(planned(q).map(|_| ()).unwrap_err().status(), 400, "{q}");
    }
    assert!(planned("source=t | stats percentile(age, 0), percentile(age, 100)").is_ok());
    assert!(parse("SELECT percentile(age, 50) FROM t", &Limits::default()).is_err());
}
