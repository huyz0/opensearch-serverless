//! docs/specs/ppl-describe AC-2 and AC-3.

#![allow(clippy::disallowed_methods)]

use oss_query::{Limits, Mapping, ppl_describe, ppl_describe_target};
use serde_json::{Value, json};

fn mapping() -> Mapping {
    Mapping::from_json(&json!({"properties": {
        "n": {"type": "long"}, "t": {"type": "text"}, "i": {"type": "integer"},
        "o": {"properties": {"b": {"type": "keyword"}, "a": {"type": "date"}}}}}))
    .unwrap()
}

fn rows(limit: usize) -> Vec<Value> {
    let out = ppl_describe("c", "idx", &mapping(), limit).unwrap();
    let v: Value = serde_json::from_str(&out).unwrap();
    v["datarows"].as_array().unwrap().clone()
}

// AC-2
#[test]
fn an_object_is_followed_by_its_fields_in_name_order_and_ordinals_start_at_zero() {
    let r = rows(100);
    let names: Vec<&str> = r.iter().map(|x| x[3].as_str().unwrap()).collect();
    let at = names.iter().position(|n| *n == "o").unwrap();
    assert_eq!(&names[at..=at + 2], ["o", "o.a", "o.b"]);
    for (i, row) in r.iter().enumerate() {
        assert_eq!(row[16], json!(i));
    }
    let ty = |n: &str| {
        r.iter().find(|x| x[3] == n).unwrap()[5]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(
        [ty("n"), ty("t"), ty("i"), ty("o"), ty("o.a"), ty("o.b")],
        ["bigint", "string", "int", "struct", "timestamp", "string"]
    );
}

// AC-2
#[test]
fn the_limit_bounds_the_rows() {
    assert_eq!(rows(2).len(), 2);
}

// AC-3
#[test]
fn only_a_plain_describe_of_one_name_is_taken() {
    let l = Limits::default();
    assert_eq!(
        ppl_describe_target("describe idx", &l).as_deref(),
        Some("idx")
    );
    assert_eq!(
        ppl_describe_target("DESCRIBE idx", &l).as_deref(),
        Some("idx")
    );
    for q in [
        "describe",
        "describe a b",
        "describe a*",
        "describe a,b",
        "describe a | fields x",
        "describe 'a'",
        "source=a | fields x",
        "show tables",
    ] {
        assert_eq!(ppl_describe_target(q, &l), None, "{q}");
    }
    let exact = format!("describe {}", "a".repeat(l.max_statement_bytes - 9));
    assert_eq!(exact.len(), l.max_statement_bytes);
    assert!(ppl_describe_target(&exact, &l).is_some());
    let long = format!("{exact}a");
    assert_eq!(ppl_describe_target(&long, &l), None);
}

// AC-3
#[test]
fn a_field_of_an_unrecorded_type_is_a_400() {
    let m = Mapping::from_json(&json!({"properties": {"g": {"type": "geo_shape"}}})).unwrap();
    assert!(ppl_describe("c", "idx", &m, 10).is_err());
}

// AC-2
#[test]
fn every_recorded_mapping_type_has_its_ppl_name() {
    for (es, ppl) in [
        ("long", "bigint"),
        ("integer", "int"),
        ("short", "smallint"),
        ("byte", "tinyint"),
        ("float", "float"),
        ("half_float", "float"),
        ("double", "double"),
        ("scaled_float", "double"),
        ("keyword", "string"),
        ("text", "string"),
        ("match_only_text", "string"),
        ("date", "timestamp"),
        ("date_nanos", "timestamp"),
        ("boolean", "boolean"),
        ("ip", "ip"),
        ("nested", "array"),
    ] {
        let m = Mapping::from_json(&json!({"properties": {"f": {"type": es}}})).unwrap();
        let out = ppl_describe("c", "idx", &m, 10).unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["datarows"][0][5], json!(ppl), "{es}");
    }
}
