//! docs/specs/sql-window: SQL window functions over one page of rows. Bodies and answers here
//! are provisional (hand-written); the stock rows are held by `recorded.rs`.

use oss_query::{Limits, Mapping, Statement, parse, plan};
use serde_json::{Value, json};

fn mapping() -> Mapping {
    Mapping::from_json(&json!({"properties": {
        "name": {"type": "keyword"}, "age": {"type": "integer"}, "city": {"type": "keyword"},
        "bio": {"type": "text"}}}))
    .unwrap()
}

fn planned(sql: &str, cap: usize) -> Result<oss_query::Plan, oss_query::Error> {
    let Statement::Select(sel) = parse(sql, &Limits::default())? else {
        panic!("a select")
    };
    plan(&sel, &mapping(), cap)
}

fn hits(docs: &[Value]) -> Value {
    json!({"hits": {"hits": docs.iter().map(|d| json!({"_id": "x", "_source": d})).collect::<Vec<_>>()}})
}

fn rows(sql: &str, docs: &[Value]) -> Vec<Vec<Value>> {
    let p = planned(sql, 200).unwrap();
    oss_query::rows(&p, &hits(docs)).unwrap()
}

fn docs() -> Vec<Value> {
    vec![
        json!({"name": "a", "age": 30, "city": "x"}),
        json!({"name": "b", "age": 30, "city": "x"}),
        json!({"name": "c", "age": 40, "city": "x"}),
        json!({"name": "d", "city": "y"}),
        json!({"name": "e", "age": 5, "city": "y"}),
    ]
}

// docs/specs/sql-window AC-1
#[test]
fn rank_functions_count_places_and_ties_within_a_partition() {
    let q = |f: &str| {
        let sql = format!("select name, {f}() over (partition by city order by age) from t");
        rows(&sql, &docs())
            .iter()
            .map(|r| r[1].as_u64().unwrap())
            .collect::<Vec<_>>()
    };
    // the search sorts by city then age, so the answer lists the rows in that order
    assert_eq!(q("rank"), [1, 1, 3, 1, 2]);
    assert_eq!(q("dense_rank"), [1, 1, 2, 1, 2]);
    assert_eq!(q("row_number"), [1, 2, 3, 1, 2]);
}

// docs/specs/sql-window AC-2
#[test]
fn aggregates_over_a_partition_or_the_whole_page() {
    let out = rows(
        "select name, sum(age) over (partition by city) from t",
        &docs(),
    );
    assert_eq!(out[0][1], json!(100));
    assert_eq!(out[3][1], json!(5));
    let out = rows("select count(*) over () from t", &docs());
    assert!(out.iter().all(|r| r[0] == json!(5)));
    let out = rows(
        "select max(age) over (partition by city) as m from t",
        &docs(),
    );
    assert_eq!(out[0][0], json!(40));
    assert_eq!(
        rows("select avg(age) over () from t", &docs())[0][0],
        json!(26.25)
    );
}

// docs/specs/sql-window AC-3
#[test]
fn the_search_is_sorted_by_the_partition_then_the_order_and_names_follow_the_text() {
    let p = planned(
        "select name, rank() over (partition by city order by age desc) from t",
        200,
    )
    .unwrap();
    assert_eq!(
        p.body()["sort"],
        json!([
            {"city": {"order": "asc", "missing": "_first"}},
            {"age": {"order": "desc", "missing": "_last"}},
        ])
    );
    assert_eq!(
        p.body()["size"],
        201,
        "one more than the cap tells it does not fit"
    );
    let p = planned("select count(*) over () as n from t", 200).unwrap();
    assert_eq!(p.body()["sort"], json!([{"_doc": {"order": "asc"}}]));
    let p = planned(
        "select name, rank() over ( order  by age ) from t where age > 1",
        200,
    )
    .unwrap();
    assert!(p.body().get("query").is_some());
    let names: Vec<_> = p.columns().iter().map(|c| c.name().to_owned()).collect();
    assert_eq!(names, ["name", "rank() over ( order  by age )"]);
}

// docs/specs/sql-window AC-3
#[test]
fn windows_with_and_without_an_order_share_one_sort() {
    let p = planned(
        "select count(*) over (partition by city), rank() over (partition by city order by age) from t",
        200,
    )
    .unwrap();
    assert_eq!(p.body()["sort"].as_array().unwrap().len(), 2);
}

// docs/specs/sql-window AC-4
#[test]
fn what_a_window_does_not_serve_is_refused_by_name() {
    for (sql, word) in [
        (
            "select lag(age) over (order by age) from t",
            "Illegal SQL expression",
        ),
        (
            "select ntile(2) over (order by age) from t",
            "Illegal SQL expression",
        ),
        ("select rank() over () from t", "ORDER BY"),
        (
            "select rank() over (order by age, name) from t",
            "one field",
        ),
        (
            "select rank() over (order by age nulls last) from t",
            "NULLS",
        ),
        (
            "select sum(age) over (partition by city, name) from t",
            "one field",
        ),
        (
            "select name, rank() over (order by age) from t order by name",
            "ORDER BY",
        ),
        (
            "select name, rank() over (order by age) from t limit 2",
            "LIMIT",
        ),
        (
            "select rank() over (order by age), name + 1 from t",
            "plain fields",
        ),
        (
            "select rank() over (order by age), rank() over (order by name) from t",
            "same PARTITION",
        ),
        (
            "select city, rank() over (order by age) from t group by city",
            "GROUP BY with a window",
        ),
        (
            "select name, rank() over (order by age) from t having age > 1",
            "with a window function",
        ),
        (
            "select sum(age) over (order by age rows between unbounded preceding and current row) from t",
            "frame clause",
        ),
        (
            "select sum(age) over (order by age range between unbounded preceding and current row) from t",
            "frame clause",
        ),
        ("select sum(name) over () from t", "numeric"),
        ("select rank() over (order by bio) from t", "bio"),
        ("select rank() over (order by nope) from t", "nope"),
    ] {
        let err = planned(sql, 200).expect_err(sql);
        assert!(err.to_json().to_string().contains(word), "{sql}: {err:?}");
    }
}

// docs/specs/sql-window AC-5
#[test]
fn a_result_past_the_cap_is_refused_and_a_table_alias_is_dropped() {
    let p = planned("select rank() over (order by age) from t", 3).unwrap();
    let five = hits(&docs());
    let err = oss_query::rows(&p, &five).expect_err("5 rows, cap 3");
    assert!(err.to_json().to_string().contains("one page"), "{err:?}");
    let p = planned(
        "select a.name, rank() over (partition by a.city order by a.age) from t a",
        200,
    )
    .unwrap();
    assert_eq!(
        p.body()["sort"][0],
        json!({"city": {"order": "asc", "missing": "_first"}})
    );
}

// docs/specs/sql-window AC-2
#[test]
fn column_types_are_as_recorded() {
    let ty = |f: &str| {
        let sql = format!("select {f} over (partition by city order by age) from t");
        let sql = if f.contains("rank") || f.contains("row") {
            sql
        } else {
            sql.replace(" order by age", "")
        };
        planned(&sql, 200).unwrap().columns()[0]
            .sql_type()
            .to_owned()
    };
    assert_eq!(ty("rank()"), "integer");
    assert_eq!(ty("count(age)"), "long");
    assert_eq!(ty("count(*)"), "long");
    assert_eq!(ty("sum(age)"), "integer");
    assert_eq!(ty("avg(age)"), "double");
    assert_eq!(ty("min(age)"), "integer");
    assert_eq!(ty("max(age)"), "integer");
}

// docs/specs/sql-window AC-8
#[test]
fn an_aggregate_with_an_order_runs_over_the_rows_so_far_and_the_ties_of_this_one() {
    let col = |sql: &str| -> Vec<Value> {
        rows(sql, &docs())
            .into_iter()
            .map(|r| r[1].clone())
            .collect()
    };
    // The fake page is in the order the search would give: city, then age.
    assert_eq!(
        col("select name, sum(age) over (partition by city order by age) from t"),
        [json!(60), json!(60), json!(100), Value::Null, json!(5)]
    );
    assert_eq!(
        col("select name, count(*) over (partition by city order by age) from t"),
        [json!(2), json!(2), json!(3), json!(1), json!(2)]
    );
    assert_eq!(
        col("select name, count(age) over (partition by city order by age) from t"),
        [json!(2), json!(2), json!(3), json!(0), json!(1)]
    );
    assert_eq!(
        col("select name, avg(age) over (partition by city order by age) from t"),
        [
            json!(30.0),
            json!(30.0),
            json!(100.0 / 3.0),
            Value::Null,
            json!(5.0)
        ]
    );
    assert_eq!(
        col("select name, min(age) over (partition by city order by age) from t"),
        [json!(30), json!(30), json!(30), Value::Null, json!(5)]
    );
    assert_eq!(
        col("select name, max(age) over (partition by city order by age) from t"),
        [json!(30), json!(30), json!(40), Value::Null, json!(5)]
    );
    // With no partition the whole page is one run.
    assert_eq!(
        col("select name, count(*) over (order by city) from t"),
        [json!(3), json!(3), json!(3), json!(5), json!(5)]
    );
}

// docs/specs/sql-window AC-8
#[test]
fn a_running_window_sorts_the_search_like_a_ranking_one() {
    let p = planned(
        "select name, sum(age) over (partition by city order by age desc) from t",
        200,
    )
    .unwrap();
    let sort = p.body()["sort"].to_string();
    assert!(
        sort.contains("\"desc\"") && sort.contains("_last"),
        "{sort}"
    );
}
