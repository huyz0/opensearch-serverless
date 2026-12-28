//! docs/specs/sql-filter: a request's `filter` is ANDed to a statement that reads rows.
//! Provisional (hand-written); that stock leaves an aggregate alone was read from 3.10.0.

use crate::common;

use oss_query::{Limits, Statement, parse, plan};
use serde_json::{Value, json};

fn filtered(sql: &str, filter: &Value) -> Result<Value, oss_query::Error> {
    let Statement::Select(sel) = parse(sql, &Limits::default())? else {
        panic!("a select")
    };
    let mut p = plan(&sel, &common::mapping(), 200)?;
    p.with_filter(filter)?;
    Ok(p.body().clone())
}

#[test]
fn a_filter_with_no_where_is_the_whole_query() {
    let f = json!({"range": {"age": {"gt": 28}}});
    let body = filtered("SELECT firstname FROM accounts", &f).unwrap();
    assert_eq!(body["query"], json!({"bool": {"filter": [f]}}));
}

#[test]
fn a_filter_beside_a_where_keeps_both() {
    let f = json!({"term": {"city": "x"}});
    let body = filtered("SELECT firstname FROM accounts WHERE age < 35", &f).unwrap();
    let must = &body["query"]["bool"]["must"];
    assert_eq!(must.as_array().map(Vec::len), Some(1), "{body}");
    assert!(must[0].to_string().contains("age"), "{body}");
    assert_eq!(body["query"]["bool"]["filter"], json!([f]));
}

#[test]
fn an_aggregate_is_left_as_the_plugin_leaves_it() {
    let f = json!({"term": {"city": "x"}});
    for sql in [
        "SELECT count(*) FROM accounts",
        "SELECT city, count(*) FROM accounts GROUP BY city",
    ] {
        let plain = common::lower(sql).unwrap();
        assert_eq!(filtered(sql, &f).unwrap(), plain, "{sql}");
    }
}

#[test]
fn a_window_reads_rows_so_it_takes_the_filter() {
    let f = json!({"term": {"city": "x"}});
    let body = filtered(
        "SELECT firstname, rank() OVER (ORDER BY age) FROM accounts",
        &f,
    )
    .unwrap();
    assert_eq!(body["query"], json!({"bool": {"filter": [f]}}));
}

#[test]
fn a_filter_that_is_not_an_object_is_refused() {
    let err = filtered("SELECT firstname FROM accounts", &json!("x")).unwrap_err();
    assert_eq!(err.status(), 400);
}
