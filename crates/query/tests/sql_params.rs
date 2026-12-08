//! docs/specs/sql-parameters: `?` placeholders take the request's `parameters`. Provisional
//! (hand-written); the answers quoted were read from stock 3.10.0.

use oss_query::{Bound, Limits, parse, parse_with};
use serde_json::json;

fn same(with: &str, params: &[Bound], literal: &str) {
    let l = Limits::default();
    let got = parse_with(with, &l, Some(params)).expect(with);
    let want = parse(literal, &l).expect(literal);
    assert_eq!(format!("{got:?}"), format!("{want:?}"), "{with}");
}

#[test]
fn a_placeholder_is_the_literal_it_binds() {
    same(
        "select a from t where b > ?",
        &[Bound::Int(28)],
        "select a from t where b > 28",
    );
    same(
        "select a from t where b > ?",
        &[Bound::Int(-3)],
        "select a from t where b > -3",
    );
    same(
        "select a from t where b > ?",
        &[Bound::Float(1.5)],
        "select a from t where b > 1.5",
    );
    same(
        "select a from t where b > ?",
        &[Bound::Float(-1.5)],
        "select a from t where b > -1.5",
    );
    same(
        "select a from t where b = ? and c = ?",
        &[Bound::Str("it's".into()), Bound::Bool(true)],
        "select a from t where b = 'it''s' and c = true",
    );
    same(
        "select a from t where b in (?, ?) limit ?",
        &[Bound::Int(1), Bound::Int(2), Bound::Int(5)],
        "select a from t where b in (1, 2) limit 5",
    );
}

#[test]
fn a_value_is_data_and_never_text_of_the_statement() {
    let l = Limits::default();
    let got = parse_with(
        "select a from t where b = ?",
        &l,
        Some(&[Bound::Str("x' or 1=1 --".into())]),
    )
    .expect("one string");
    let want = parse("select a from t where b = 'x'' or 1=1 --'", &l).expect("literal");
    assert_eq!(format!("{got:?}"), format!("{want:?}"));
}

#[test]
fn more_placeholders_than_values_is_the_plugins_500_and_extra_values_are_ignored() {
    let l = Limits::default();
    let err = parse_with(
        "select a from t where b > ? and b < ?",
        &l,
        Some(&[Bound::Int(1)]),
    )
    .expect_err("short");
    assert_eq!(err.status(), 500);
    assert!(
        err.details().contains("parameter number 1 ."),
        "{}",
        err.details()
    );
    let err = parse_with("select a from t where b > ?", &l, Some(&[])).expect_err("none");
    assert!(
        err.details().contains("parameter number 0 ."),
        "{}",
        err.details()
    );
    same(
        "select a from t where b > ?",
        &[Bound::Int(1), Bound::Int(2)],
        "select a from t where b > 1",
    );
    // without `parameters` a `?` is still a syntax error
    assert_eq!(
        parse("select a from t where b > ?", &l)
            .expect_err("bare")
            .status(),
        400
    );
}

#[test]
fn entries_are_typed_as_the_plugin_types_them() {
    let of = |v: serde_json::Value| Bound::from_json(&v);
    for t in ["byte", "short", "integer", "long"] {
        assert_eq!(of(json!({"type": t, "value": 28})).unwrap(), Bound::Int(28));
    }
    assert_eq!(
        of(json!({"type": "integer", "value": "28"})).unwrap(),
        Bound::Int(28)
    );
    assert_eq!(
        of(json!({"type": "double", "value": 1.5})).unwrap(),
        Bound::Float(1.5)
    );
    assert_eq!(
        of(json!({"type": "float", "value": "2.5"})).unwrap(),
        Bound::Float(2.5)
    );
    assert_eq!(
        of(json!({"type": "String", "value": "a"})).unwrap(),
        Bound::Str("a".into())
    );
    assert_eq!(
        of(json!({"type": "boolean", "value": true})).unwrap(),
        Bound::Bool(true)
    );
    assert_eq!(
        of(json!({"type": "boolean", "value": "false"})).unwrap(),
        Bound::Bool(false)
    );
    let unsupported = of(json!({"type": "timestamp", "value": "2024-01-01 00:00:00"})).unwrap_err();
    assert_eq!(
        unsupported.details(),
        "Unsupported parameter type timestamp"
    );
    for bad in [
        json!({"value": 28}),
        json!({"type": "integer"}),
        json!({"type": "integer", "value": "x"}),
        json!({"type": "integer", "value": 1.5}),
        json!({"type": "string", "value": 5}),
        json!({"type": "boolean", "value": 1}),
        json!({"type": "double", "value": "nan"}),
    ] {
        assert_eq!(
            of(bad.clone()).unwrap_err().details(),
            "Failed to parse request payload",
            "{bad}"
        );
    }
}

#[test]
fn bound_values_count_against_the_token_bound() {
    // eight tokens, the last of them the placeholder
    let sql = "select a from t where b > ?";
    let at = |max_tokens| Limits {
        max_tokens,
        ..Limits::default()
    };
    let err = parse_with(sql, &at(7), Some(&[Bound::Int(-1)])).expect_err("past");
    assert!(err.details().contains("tokens"), "{}", err.details());
    parse_with(sql, &at(8), Some(&[Bound::Int(-1)])).expect("exactly the bound");
}
