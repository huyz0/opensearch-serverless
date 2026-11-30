//! docs/specs/ppl-fillnull AC-2 to AC-4.

#![allow(clippy::disallowed_methods)]

use oss_query::{Format, Limits, Mapping, parse_ppl, plan, rows, write};
use serde_json::{Value, json};

fn mapping() -> Mapping {
    Mapping::from_json(&json!({"properties": {
        "name": {"type": "keyword"}, "age": {"type": "integer"}, "balance": {"type": "double"},
        "joined": {"type": "date"}}}))
    .unwrap()
}

fn planned(ppl: &str) -> Result<oss_query::Plan, oss_query::Error> {
    plan(&parse_ppl(ppl, &Limits::default())?, &mapping(), 200)
}

fn answer(ppl: &str, docs: &[Value]) -> Value {
    let p = planned(ppl).unwrap();
    let hits: Vec<Value> = docs.iter().map(|d| json!({"_source": d})).collect();
    let r = rows(
        &p,
        &json!({"hits": {"total": {"value": hits.len()}, "hits": hits}}),
    )
    .unwrap();
    serde_json::from_str(&write(Format::Jdbc, &p, &r, 1 << 16).unwrap()).unwrap()
}

// AC-2
#[test]
fn a_fill_reads_only_its_fields_and_adds_no_script() {
    let plain = planned("source=t | fields name, age")
        .unwrap()
        .body()
        .clone();
    for q in [
        "source=t | fillnull with 0 in age | fields name, age",
        "source=t | fillnull using age = 0 | fields name, age",
        "source=t | fillnull value=0 age | fields name, age",
    ] {
        assert_eq!(planned(q).unwrap().body(), &plain, "{q}");
    }
}

// AC-3
#[test]
fn a_present_value_is_kept_and_a_missing_or_null_one_is_filled() {
    let docs = [
        json!({"name": "a", "age": 5}),
        json!({"name": "b"}),
        json!({"name": "c", "age": null}),
    ];
    let v = answer(
        "source=t | fillnull with 7 in age | fields name, age",
        &docs,
    );
    assert_eq!(v["datarows"], json!([["a", 5], ["b", 7], ["c", 7]]));
    assert_eq!(v["schema"][1]["type"], "int");
    let v = answer(
        "source=t | fillnull using name = 'z', balance = 1.5 | fields name, balance",
        &[json!({})],
    );
    assert_eq!(v["datarows"], json!([["z", 1.5]]));
}

#[test]
fn the_column_is_filled_in_place_without_fields() {
    let v = answer("source=t | fillnull with 0 in age", &[json!({"name": "a"})]);
    let names: Vec<&str> = v["schema"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["balance", "joined", "name", "age"]);
    assert_eq!(v["datarows"], json!([[null, null, "a", 0]]));
}

// AC-4
#[test]
fn the_unsupported_shapes_are_refused() {
    for q in [
        "source=t | fillnull with 0 in nope",
        "source=t | fillnull with 'x' in age",
        "source=t | fillnull with 0 in name",
        "source=t | fillnull with 0 in joined",
        "source=t | fillnull with 1.5 in age",
        "source=t | fillnull with 0",
        "source=t | fillnull",
        "source=t | fillnull using age 0",
        "source=t | fillnull value=0",
        "source=t | fillnull with 0 in age | stats count()",
        "source=t | fillnull with 0 in age | dedup name",
    ] {
        assert!(planned(q).is_err(), "{q}");
    }
}

#[test]
fn a_later_fill_of_a_field_wins_and_other_fields_keep_theirs() {
    let v = answer(
        "source=t | fillnull with 1 in age, balance | fillnull with 2 in age | fields age, balance",
        &[json!({})],
    );
    assert_eq!(v["datarows"], json!([[2, 1]]));
}
