//! docs/specs/ppl-parse AC-2 to AC-4.

#![allow(clippy::disallowed_methods)]

use oss_query::{Format, Limits, Mapping, parse_ppl, plan, rows, write};
use serde_json::{Value, json};

fn mapping() -> Mapping {
    Mapping::from_json(&json!({"properties": {
        "name": {"type": "keyword"}, "age": {"type": "integer"}}}))
    .unwrap()
}

fn planned(ppl: &str) -> Result<oss_query::Plan, oss_query::Error> {
    plan(&parse_ppl(ppl, &Limits::default())?, &mapping(), 200)
}

fn answer(ppl: &str, doc: &Value) -> Value {
    let p = planned(ppl).unwrap();
    let hits = json!({"hits": {"total": {"value": 1}, "hits": [{"_source": doc}]}});
    let r = rows(&p, &hits).unwrap();
    serde_json::from_str(&write(Format::Jdbc, &p, &r, 1 << 16).unwrap()).unwrap()
}

// AC-2
#[test]
fn a_parse_reads_only_its_field_and_adds_no_script() {
    let plain = planned("source=t | fields name").unwrap().body().clone();
    let parsed = planned("source=t | parse name '(?<a>.)' | fields a")
        .unwrap()
        .body()
        .clone();
    assert_eq!(plain, parsed);
}

// AC-3
#[test]
fn a_miss_gives_empty_strings_and_a_null_gives_null() {
    let q = "source=t | parse name '(?<d>[0-9]+)-(?<w>[a-z]+)' | fields d, w";
    assert_eq!(
        answer(q, &json!({"name": "12-ab"}))["datarows"],
        json!([["12", "ab"]])
    );
    assert_eq!(
        answer(q, &json!({"name": "none"}))["datarows"],
        json!([["", ""]])
    );
    assert_eq!(
        answer(q, &json!({"age": 3}))["datarows"],
        json!([[null, null]])
    );
}

#[test]
fn a_second_parse_adds_its_groups_after_the_first() {
    let v = answer(
        "source=t | parse name '(?<a>.)' | parse name '(?<b>.$)'",
        &json!({"name": "xyz", "age": 1}),
    );
    let names: Vec<&str> = v["schema"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["name", "age", "a", "b"]);
    assert_eq!(v["datarows"], json!([["xyz", 1, "x", "z"]]));
}

// AC-4
#[test]
fn unsupported_patterns_and_a_parsed_name_in_where_are_refused() {
    let long = "a".repeat(1025);
    for q in [
        "source=t | parse name '(?<a>.)\\1'".to_owned(),
        "source=t | parse name '(?<a>.)(?=x)'".to_owned(),
        "source=t | parse name '.'".to_owned(),
        "source=t | parse name '(?<a_b>.)'".to_owned(),
        "source=t | parse name '(?<1a>.)'".to_owned(),
        "source=t | parse name '(?<a>.'".to_owned(),
        format!("source=t | parse name '(?<a>{long})'"),
        "source=t | parse name".to_owned(),
        "source=t | parse name '(?<a>.)' | where a = 'x'".to_owned(),
    ] {
        assert!(planned(&q).is_err(), "{q}");
    }
}

// AC-4: the bound is on bytes, and a pattern of exactly 1,024 is served.
#[test]
fn a_pattern_of_exactly_the_bound_is_served() {
    let body = "a".repeat(1018);
    let ok = format!("source=t | parse name '(?<a>{body})'");
    assert_eq!(ok.matches("(?<a>").count(), 1);
    assert!(planned(&ok).is_ok());
    let over = format!("source=t | parse name '(?<a>{body}a)'");
    assert!(planned(&over).is_err());
}
