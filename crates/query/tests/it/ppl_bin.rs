//! docs/specs/ppl-bin: `bin <field> span=<n>` labels a number with its bucket as text.
//! Provisional (hand-written); the rows are held by `recorded_ppl.rs`.

use crate::common;

use oss_query::{Limits, parse_ppl, plan};

fn err(q: &str) -> String {
    let sel = match parse_ppl(q, &Limits::default()) {
        Err(e) => return e.to_string(),
        Ok(s) => s,
    };
    plan(&sel, &common::mapping(), 200)
        .map(|_| String::new())
        .unwrap_or_else(|e| e.to_string())
}

#[test]
fn a_bin_over_a_number_plans_and_reads_the_field() {
    let sel = parse_ppl(
        "source=accounts | bin age span=10 as b | fields b",
        &Limits::default(),
    )
    .unwrap();
    let p = plan(&sel, &common::mapping(), 200).unwrap();
    assert_eq!(p.body()["_source"]["includes"], serde_json::json!(["age"]));
}

#[test]
fn what_stock_does_differently_is_refused_by_name() {
    assert!(err("source=accounts | bin age").contains("bin needs span=<whole number>"));
    assert!(
        err("source=accounts | bin age bins=3").contains("span=<whole number> and as <name> only")
    );
    assert!(err("source=accounts | bin age span=2.5").contains("bin takes a whole number span"));
    assert!(err("source=accounts | bin age span=0").contains("bin needs a span above zero"));
    assert!(err("source=accounts | bin firstname span=10").contains("bin takes a numeric field"));
    assert!(
        err("source=accounts | bin age span=10 | stats count() by age")
            .contains("stats by a column made by eval or bin")
    );
    assert!(
        err("source=accounts | bin age span=10 as b | stats sum(b)")
            .contains("stats over a column made by eval or bin")
    );
}

#[test]
fn a_bin_replaces_an_eval_of_the_same_name() {
    let sel = parse_ppl(
        "source=accounts | eval b=balance | bin age span=10 as b | fields b",
        &Limits::default(),
    )
    .unwrap();
    let p = plan(&sel, &common::mapping(), 200).unwrap();
    assert_eq!(p.body()["_source"]["includes"], serde_json::json!(["age"]));
}
