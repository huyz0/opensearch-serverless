//! docs/specs/sql-round: `round(x[, digits])` as the plugin answers it. Provisional
//! (hand-written); the rows are held by the recorded replays.

#![allow(clippy::disallowed_methods)]

use oss_query::{Format, Limits, Mapping, Statement, parse, plan, rows, write};
use serde_json::{Value, json};

fn cell(sql: &str, doc: &Value) -> Value {
    let m = Mapping::from_json(&json!({"properties": {
        "age": {"type": "long"}, "balance": {"type": "double"}, "name": {"type": "keyword"}}}))
    .unwrap();
    let Statement::Select(s) = parse(sql, &Limits::default()).unwrap() else {
        panic!("not a select");
    };
    let p = plan(&s, &m, 200).unwrap();
    let answer = json!({"hits": {"total": {"value": 1}, "hits": [{"_source": doc}]}});
    let r = rows(&p, &answer).unwrap();
    let out: Value = serde_json::from_str(&write(Format::Jdbc, &p, &r, 1 << 16).unwrap()).unwrap();
    out["datarows"][0][0].clone()
}

#[test]
fn a_double_rounds_half_away_from_zero_to_the_digits() {
    let d = |b: f64| json!({"age": 1, "balance": b, "name": "x"});
    assert_eq!(cell("SELECT round(balance) FROM t", &d(10.5)), json!(11.0));
    assert_eq!(
        cell("SELECT round(balance) FROM t", &d(-10.5)),
        json!(-11.0)
    );
    assert_eq!(cell("SELECT round(balance) FROM t", &d(10.4)), json!(10.0));
    assert_eq!(
        cell("SELECT round(balance, 1) FROM t", &d(-5.25)),
        json!(-5.3)
    );
    assert_eq!(
        cell("SELECT round(balance, 1) FROM t", &d(5.24)),
        json!(5.2)
    );
    assert_eq!(
        cell("SELECT round(balance, 0 - 1) FROM t", &d(-5.25)),
        json!(-10.0)
    );
    assert_eq!(
        cell("SELECT round(balance, 0 - 1) FROM t", &d(4.0)),
        json!(0.0)
    );
}

#[test]
fn a_whole_number_keeps_its_type_and_rounds_only_to_tens() {
    let d = |n: i64| json!({"age": n, "balance": 0.0, "name": "x"});
    assert_eq!(cell("SELECT round(age) FROM t", &d(35)), json!(35));
    assert_eq!(cell("SELECT round(age, 2) FROM t", &d(35)), json!(35));
    assert_eq!(cell("SELECT round(age, 0 - 1) FROM t", &d(35)), json!(40));
    assert_eq!(cell("SELECT round(age, 0 - 1) FROM t", &d(-35)), json!(-40));
    assert_eq!(cell("SELECT round(age, 0 - 1) FROM t", &d(34)), json!(30));
    assert_eq!(cell("SELECT round(age, 0 - 1) FROM t", &d(-34)), json!(-30));
    assert_eq!(cell("SELECT round(age, 0 - 2) FROM t", &d(150)), json!(200));
    assert_eq!(cell("SELECT round(age, 0 - 30) FROM t", &d(150)), json!(0));
    assert_eq!(
        cell("SELECT round(age, 0 - 1) FROM t", &d(i64::MAX)),
        Value::Null
    );
}

#[test]
fn a_text_value_or_a_bad_digit_count_is_null_and_the_call_checks_its_arity() {
    let d = json!({"age": 1, "balance": 1.5, "name": "x"});
    assert_eq!(cell("SELECT round(name) FROM t", &d), Value::Null);
    assert_eq!(cell("SELECT round(balance, 1000) FROM t", &d), Value::Null);
    assert_eq!(cell("SELECT round(balance, name) FROM t", &d), Value::Null);
    assert_eq!(
        cell("SELECT round(balance, 3000000000) FROM t", &d),
        Value::Null
    );
    for q in ["SELECT round() FROM t", "SELECT round(age, 1, 2) FROM t"] {
        assert!(parse(q, &Limits::default()).is_err(), "{q}");
    }
}
