//! docs/specs/ppl-flatten AC-2 and AC-3.

#![allow(clippy::disallowed_methods)]

use oss_query::{Format, Limits, Mapping, parse_ppl, plan, rows, write};
use serde_json::{Value, json};

fn mapping() -> Mapping {
    Mapping::from_json(&json!({"properties": {
        "name": {"type": "keyword"},
        "zip": {"type": "keyword"},
        "address": {"properties": {"zip": {"type": "keyword"}, "street": {"type": "text"}}},
        "deep": {"properties": {"inner": {"properties": {"x": {"type": "keyword"}}}}}}}))
    .unwrap()
}

fn planned(ppl: &str) -> Result<oss_query::Plan, oss_query::Error> {
    plan(&parse_ppl(ppl, &Limits::default())?, &mapping(), 200)
}

fn answer(ppl: &str) -> Value {
    let p = planned(ppl).unwrap();
    let doc = json!({"name": "a", "zip": "Z", "address": {"zip": "111", "street": "main"}});
    let hits = json!({"hits": {"total": {"value": 1}, "hits": [{"_source": doc}]}});
    let r = rows(&p, &hits).unwrap();
    serde_json::from_str(&write(Format::Jdbc, &p, &r, 1 << 16).unwrap()).unwrap()
}

fn names(v: &Value) -> Vec<&str> {
    v["schema"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect()
}

// AC-2
#[test]
fn lifted_names_resolve_in_fields_and_in_fields_minus() {
    let v = answer("source=t | flatten address | fields name, street");
    assert_eq!(v["datarows"], json!([["a", "main"]]));
    let v = answer("source=t | flatten address | fields - name");
    let n = names(&v);
    assert!(!n.contains(&"name"));
    assert_eq!(&n[n.len() - 2..], ["street", "zip"]);
}

#[test]
fn a_mapped_name_keeps_meaning_the_field() {
    let v = answer("source=t | flatten address | fields zip");
    assert_eq!(v["datarows"], json!([["Z"]]));
}

#[test]
fn given_names_replace_the_leaf_names_in_leaf_order() {
    let v = answer("source=t | flatten address as (a, b) | fields a, b");
    assert_eq!(v["datarows"], json!([["main", "111"]]));
}

#[test]
fn the_object_stays_and_the_leaves_follow_the_existing_columns() {
    let v = answer("source=t | flatten address");
    let n = names(&v);
    assert_eq!(&n[n.len() - 2..], ["street", "zip"]);
    assert!(n.contains(&"address"));
}

// AC-3
#[test]
fn the_unsupported_shapes_are_refused() {
    for q in [
        "source=t | flatten name",
        "source=t | flatten nope",
        "source=t | flatten deep",
        "source=t | flatten address as (a)",
        "source=t | flatten address | where street = 'x'",
        "source=t | flatten address | stats count() by street",
    ] {
        assert!(planned(q).is_err(), "{q}");
    }
}
