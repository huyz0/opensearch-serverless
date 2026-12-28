//! docs/specs/ppl-span: `stats ... by span(field, n)` buckets a number. Provisional
//! (hand-written); the rows are held by `recorded_ppl.rs`.

use crate::common;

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
        "source=t | stats count() by span(age, 1d)",
        "source=t | stats count() by span(created, 10)",
        "source=t | stats count() by span(created, 2y)",
        "source=t | stats count() by span(created, 1w)",
        "source=t | stats count() by span(created, 0d)",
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

#[test]
fn a_span_of_a_date_is_a_date_histogram_read_back_as_a_timestamp() {
    let p = planned("source=t | stats count() by span(created, 12h), span(created, 1M)").unwrap();
    let src = &p.body()["aggregations"]["composite_buckets"]["composite"]["sources"];
    let a = &src[0]["span(created,12h)"]["date_histogram"];
    assert_eq!(a["fixed_interval"], "12h");
    assert_eq!(a["field"], "created");
    assert_eq!(a["missing_bucket"], true);
    assert!(a.get("calendar_interval").is_none());
    let b = &src[1]["span(created,1M)"]["date_histogram"];
    assert_eq!(b["calendar_interval"], "1M");
    assert!(b.get("fixed_interval").is_none());
    let key = |a: Value, b: Value| {
        json!({"key": {"span(created,12h)": a, "span(created,1M)": b}, "doc_count": 1,
            "count(*)": {"value": 1}})
    };
    let answer = json!({"aggregations": {"composite_buckets": {"buckets": [
        key(json!(1_709_214_330_000_i64), json!(951_868_800_000_i64)),
        key(json!(-1000), json!(-2_208_988_800_000_i64)),
        key(Value::Null, json!("text"))]}}});
    let cell = |r: usize, c: usize| oss_query::rows(&p, &answer).unwrap()[r][c].clone();
    assert_eq!(cell(0, 1), json!("2024-02-29 13:45:30"));
    assert_eq!(cell(0, 2), json!("2000-03-01 00:00:00"));
    assert_eq!(cell(1, 1), json!("1969-12-31 23:59:59"));
    assert_eq!(cell(1, 2), json!("1900-01-01 00:00:00"));
    assert_eq!(cell(2, 1), Value::Null);
    assert_eq!(cell(2, 2), Value::Null);
}

#[test]
fn a_date_span_names_every_unit_and_a_far_away_key_is_null() {
    for (unit, want) in [
        ("30s", "30s"),
        ("5m", "5m"),
        ("2h", "2h"),
        ("7d", "7d"),
        ("1y", "1y"),
    ] {
        let p = planned(&format!(
            "source=t | stats count() by span(created, {unit})"
        ))
        .unwrap();
        let src = &p.body()["aggregations"]["composite_buckets"]["composite"]["sources"][0];
        let s = &src[format!("span(created,{unit})")]["date_histogram"];
        let got = s
            .get("fixed_interval")
            .or_else(|| s.get("calendar_interval"));
        assert_eq!(got.unwrap(), want, "{unit}");
    }
    let p = planned("source=t | stats count() by span(created, 1d)").unwrap();
    let far = json!({"aggregations": {"composite_buckets": {"buckets": [
        {"key": {"span(created,1d)": 253_402_300_800_000_i64}, "doc_count": 1, "count(*)": {"value": 1}},
        {"key": {"span(created,1d)": 253_402_300_799_000_i64}, "doc_count": 1, "count(*)": {"value": 1}}]}}});
    let r = oss_query::rows(&p, &far).unwrap();
    assert_eq!(r[0][1], Value::Null);
    assert_eq!(r[1][1], json!("9999-12-31 23:59:59"));
}

#[test]
fn a_timestamp_is_right_on_the_days_around_century_and_leap_boundaries() {
    let p = planned("source=t | stats count() by span(created, 1d)").unwrap();
    for (ms, want) in [
        (-2_203_891_200_000_i64, "1900-03-01 00:00:00"),
        (-2_203_934_400_000, "1900-02-28 12:00:00"),
        (951_868_799_000, "2000-02-29 23:59:59"),
        (4_107_542_400_000, "2100-03-01 00:00:00"),
        (-8_515_238_400_000, "1700-03-01 00:00:00"),
    ] {
        let answer = json!({"aggregations": {"composite_buckets": {"buckets": [
            {"key": {"span(created,1d)": ms}, "doc_count": 1, "count(*)": {"value": 1}}]}}});
        assert_eq!(
            oss_query::rows(&p, &answer).unwrap()[0][1],
            json!(want),
            "{ms}"
        );
    }
}

// AC-4
#[test]
fn a_named_span_names_its_column() {
    for q in [
        "source=t | stats count() as c by span(age, 10) as b, city",
        "source=t | stats count() as c by city, span(age, 10) as b",
    ] {
        let p = planned(q).unwrap();
        let names: Vec<&str> = p.columns().iter().map(|c| c.name()).collect();
        assert!(
            names.contains(&"b") && !names.contains(&"span(age,10)"),
            "{q}: {names:?}"
        );
    }
    let err = planned("source=t | stats count() by city as x").expect_err("alias on a plain field");
    assert_eq!(err.status(), 400, "{err:?}");
}
