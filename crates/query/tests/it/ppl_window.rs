//! docs/specs/ppl-window AC-2 to AC-4.

#![allow(clippy::disallowed_methods)]

use oss_query::{Format, Limits, Mapping, parse_ppl, plan, rows, write};
use serde_json::{Value, json};

const CAP: usize = 4;

fn mapping() -> Mapping {
    Mapping::from_json(&json!({"properties": {
        "name": {"type": "keyword"}, "age": {"type": "integer"}, "city": {"type": "keyword"},
        "balance": {"type": "double"}}}))
    .unwrap()
}

fn planned(ppl: &str) -> Result<oss_query::Plan, oss_query::Error> {
    plan(&parse_ppl(ppl, &Limits::default())?, &mapping(), CAP)
}

fn answer(ppl: &str, docs: &[Value]) -> Result<Value, oss_query::Error> {
    let p = planned(ppl)?;
    let hits: Vec<Value> = docs.iter().map(|d| json!({"_source": d})).collect();
    let r = rows(
        &p,
        &json!({"hits": {"total": {"value": hits.len()}, "hits": hits}}),
    )?;
    Ok(serde_json::from_str(&write(Format::Jdbc, &p, &r, 1 << 16).unwrap()).unwrap())
}

fn people() -> Vec<Value> {
    vec![
        json!({"name": "a", "age": 10, "city": "x", "balance": 1.5}),
        json!({"name": "b", "age": 20, "city": "y", "balance": 2.5}),
        json!({"name": "c", "city": "x"}),
        json!({"name": "d", "age": 40, "city": "x", "balance": 4.0}),
    ]
}

// AC-2
#[test]
fn the_body_is_the_plain_selects_with_one_more_row_in_index_order() {
    let body = planned("source=t | streamstats sum(age) as s | fields name, s")
        .unwrap()
        .body()
        .clone();
    assert_eq!(body["size"], CAP + 1);
    assert_eq!(body["sort"], json!([{"_doc": {"order": "asc"}}]));
    assert_eq!(body["_source"]["includes"], json!(["name", "age"]));
    assert!(!body.to_string().contains("script"));
    assert!(body.get("aggregations").is_none() && body.get("aggs").is_none());
}

#[test]
fn a_sort_before_the_window_is_the_searchs_order() {
    let body = planned("source=t | sort age | trendline sma(2, age) as m")
        .unwrap()
        .body()
        .clone();
    assert_eq!(body["sort"][0]["age"]["order"], "asc");
}

// AC-3
#[test]
fn a_result_over_the_cap_is_refused_and_one_at_the_cap_is_answered() {
    let q = "source=t | streamstats count() as n | fields n";
    let mut docs = people();
    assert!(answer(q, &docs).is_ok());
    docs.push(json!({"name": "e"}));
    let e = answer(q, &docs).unwrap_err();
    assert!(
        e.to_string().contains("one page of rows") || format!("{e:?}").contains("one page"),
        "{e:?}"
    );
}

#[test]
fn a_head_before_the_command_lifts_the_check_and_one_after_it_keeps_rows() {
    let mut docs = people();
    docs.push(json!({"name": "e", "age": 5}));
    let v = answer(
        "source=t | head 4 | streamstats count() as n | fields n",
        &docs[..4],
    )
    .unwrap();
    assert_eq!(v["datarows"].as_array().unwrap().len(), 4);
    let body = planned("source=t | head 3 | streamstats count() as n")
        .unwrap()
        .body()
        .clone();
    assert_eq!(body["size"], 3);
    let v = answer(
        "source=t | streamstats count() as n | head 2 from 1 | fields name, n",
        &people(),
    )
    .unwrap();
    assert_eq!(v["datarows"], json!([["b", 2], ["c", 3]]));
}

#[test]
fn streamstats_skips_nulls_and_windows_the_rows() {
    let v = answer(
        "source=t | streamstats sum(age) as s, avg(age) as a, min(age) as lo, max(age) as hi, count(age) as c | fields name, s, a, lo, hi, c",
        &people(),
    )
    .unwrap();
    assert_eq!(
        v["datarows"],
        json!([
            ["a", 10, 10.0, 10, 10, 1],
            ["b", 30, 15.0, 10, 20, 2],
            ["c", 30, 15.0, 10, 20, 2],
            ["d", 70, 70.0 / 3.0, 10, 40, 3]
        ])
    );
    let v = answer(
        "source=t | streamstats window=2 avg(age) as a | fields name, a",
        &people(),
    )
    .unwrap();
    assert_eq!(
        v["datarows"],
        json!([["a", 10.0], ["b", 15.0], ["c", 20.0], ["d", 40.0]])
    );
}

#[test]
fn eventstats_gives_every_row_its_groups_value_and_lists_by_group() {
    let v = answer(
        "source=t | eventstats count() as c, sum(age) as t | fields name, c, t",
        &people(),
    )
    .unwrap();
    assert_eq!(v["datarows"][0], json!(["a", 4, 70]));
    assert_eq!(v["datarows"][3], json!(["d", 4, 70]));
    let v = answer(
        "source=t | eventstats max(age) as m by city | fields name, city, m",
        &people(),
    )
    .unwrap();
    assert_eq!(
        v["datarows"],
        json!([
            ["a", "x", 40],
            ["c", "x", 40],
            ["d", "x", 40],
            ["b", "y", 20]
        ])
    );
    let v = answer(
        "source=t | eventstats sum(balance) as t | fields t",
        &people(),
    )
    .unwrap();
    assert_eq!(v["datarows"][0], json!([8.0]));
}

#[test]
fn a_trendline_drops_rows_without_the_field_and_waits_for_a_full_window() {
    let v = answer(
        "source=t | trendline sma(2, age) as m | fields name, m",
        &people(),
    )
    .unwrap();
    assert_eq!(
        v["datarows"],
        json!([["a", null], ["b", 15.0], ["d", 30.0]])
    );
    assert_eq!(v["schema"][1]["type"], "double");
    let v = answer(
        "source=t | trendline sma(2, age) as m sma(3, age) as n | fields m, n",
        &people(),
    )
    .unwrap();
    assert_eq!(
        v["datarows"],
        json!([[null, null], [15.0, null], [30.0, 23.333333333333332]])
    );
}

#[test]
fn the_column_types_follow_the_function_and_the_field() {
    let v = answer(
        "source=t | streamstats count() as c, sum(age) as s, sum(balance) as b, avg(age) as a, max(age) as m",
        &people(),
    )
    .unwrap();
    let types: Vec<&str> = v["schema"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        &types[types.len() - 5..],
        ["bigint", "bigint", "double", "double", "int"]
    );
}

// AC-4
#[test]
fn the_unsupported_shapes_are_refused() {
    for q in [
        "source=t | streamstats count() as n | where n > 1",
        "source=t | streamstats count() as n | sort n",
        "source=t | streamstats count() as n | stats count()",
        "source=t | streamstats count() as n | eval x = 1",
        "source=t | streamstats count() as n | trendline sma(2, age) as m",
        "source=t | stats count() by city | streamstats count() as n",
        "source=t | dedup city | streamstats count() as n",
        "source=t | fillnull with 0 in age | streamstats count() as n",
        "source=t | streamstats sum(name) as n",
        "source=t | streamstats sum(nope) as n",
        "source=t | streamstats count() by city",
        "source=t | streamstats current=false count() as n",
        "source=t | streamstats window=0 count() as n",
        "source=t | streamstats dc(age) as n",
        "source=t | eventstats count() as n by city, name",
        "source=t | eventstats sum(age) as n by nope",
        "source=t | trendline sma(2, age)",
        "source=t | trendline sma(1, age) as m",
        "source=t | trendline wma(2, age) as m",
        "source=t | trendline sort age sma(2, age) as m",
        "source=t | trendline sma(2, name) as m",
    ] {
        assert!(planned(q).is_err(), "{q}");
    }
}
