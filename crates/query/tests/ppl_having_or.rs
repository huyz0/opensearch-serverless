//! docs/specs/ppl-stats-where AC-6: `where` after `stats` with comparisons joined by `or`.
//! Provisional (hand-written); the rows are held by `recorded_ppl.rs`.

mod common;

use oss_query::{Limits, parse_ppl, plan};
use serde_json::{Value, json};

fn planned(q: &str) -> Result<oss_query::Plan, oss_query::Error> {
    plan(&parse_ppl(q, &Limits::default())?, &common::mapping(), 200)
}

fn answer() -> Value {
    json!({"aggregations": {"composite_buckets": {"buckets": [
        {"key": {"city": "x"}, "doc_count": 3, "count(*)": {"value": 3}},
        {"key": {"city": "y"}, "doc_count": 2, "count(*)": {"value": 2}},
        {"key": {"city": "z"}, "doc_count": 1, "count(*)": {"value": 1}},
        {"key": {"city": null}, "doc_count": 1, "count(*)": {"value": 1}}]}}})
}

fn cities(q: &str) -> Vec<Value> {
    let p = planned(q).unwrap();
    oss_query::rows(&p, &answer())
        .unwrap()
        .into_iter()
        .map(|r| r[1].clone())
        .collect()
}

#[test]
fn a_group_row_stays_when_any_of_the_or_terms_holds() {
    assert_eq!(
        cities("source=t | stats count() as c by city | where c > 2 or city = 'z'"),
        vec![json!("x"), json!("z")]
    );
    assert_eq!(
        cities("source=t | stats count() as c by city | where c > 2 or c < 2 or city = 'y'"),
        vec![json!("x"), json!("y"), json!("z"), Value::Null]
    );
    // A missing key never equals a string, and nothing holds: no rows.
    assert!(
        cities("source=t | stats count() as c by city | where c > 5 or city = 'nope'").is_empty()
    );
    // The group test stays a test of the row, not a filter of the search.
    let q = "source=t | stats count() as c by city | where c > 2 or city = 'z'";
    assert!(planned(q).unwrap().body().get("query").is_none());
}

#[test]
fn an_or_group_and_an_and_chain_in_two_wheres_both_apply() {
    assert_eq!(
        cities("source=t | stats count() as c by city | where c > 1 | where c > 2 or city = 'y'"),
        vec![json!("x"), json!("y")]
    );
    assert_eq!(
        cities("source=t | stats count() as c by city | where c < 3 | where c > 1 or city = 'z'"),
        vec![json!("y"), json!("z")]
    );
}

#[test]
fn string_comparisons_order_the_keys() {
    assert_eq!(
        cities("source=t | stats count() as c by city | where city > 'x' or c > 5"),
        vec![json!("y"), json!("z")]
    );
    assert_eq!(
        cities("source=t | stats count() as c by city | where city < 'y' or c > 5"),
        vec![json!("x")]
    );
    assert_eq!(
        cities("source=t | stats count() as c by city | where city >= 'y' or c > 5"),
        vec![json!("y"), json!("z")]
    );
    assert_eq!(
        cities("source=t | stats count() as c by city | where city <= 'x' or city != 'x'"),
        vec![json!("x"), json!("y"), json!("z")]
    );
}

#[test]
fn what_or_cannot_hold_is_refused_by_name() {
    for (q, said) in [
        (
            "source=t | stats count() as c by city | where c > 1 or city = 'y' and c < 5",
            "joined by and, or joined by or, not both",
        ),
        (
            "source=t | stats count() as c by city | where c > 1 or c < 0 | where c > 1 or c < 0",
            "one where with or",
        ),
        (
            "source=t | stats count() as c by city | where c > 1 or c > null",
            "comparisons of an aggregate or a group field",
        ),
        (
            "source=t | stats count() as c by city | where c > 1 or nope = 1",
            "must name an aggregate or a group field",
        ),
        (
            "source=t | stats count() as c | where c > 1 or c < 0 | dedup c",
            "stats and dedup",
        ),
    ] {
        let err = planned(q).map(|_| ()).unwrap_err();
        assert_eq!(err.status(), 400, "{q}");
        assert!(err.details().contains(said), "{q}: {}", err.details());
    }
}
