//! docs/specs/sql-join: a SQL `JOIN` of two indices on equal fields. Bodies and answers
//! here are provisional (hand-written); the stock rows are held by `recorded.rs`.

use oss_query::{Format, Limits, Mapping, Statement, parse, plan_join, write};
use serde_json::{Value, json};

fn mapping() -> Mapping {
    Mapping::from_json(&json!({"properties": {
        "name": {"type": "keyword"}, "n": {"type": "integer"}, "k": {"type": "keyword"}}}))
    .unwrap()
}

fn hits(docs: Vec<Value>) -> Value {
    json!({"hits": {"hits": docs.into_iter().map(|d| json!({"_id": "x", "_source": d})).collect::<Vec<_>>()}})
}

fn run(sql: &str) -> Result<(Vec<String>, Vec<Vec<Value>>), oss_query::Error> {
    let Statement::Select(sel) = parse(sql, &Limits::default())? else {
        panic!("a select")
    };
    let jp = plan_join(&sel, &mapping(), &mapping(), 200)?;
    let left = hits(vec![
        json!({"name": "ann", "k": "1"}),
        json!({"name": "bob", "k": "2"}),
        json!({"name": "cy", "k": "9"}),
    ]);
    let right = hits(vec![
        json!({"n": 10, "k": "1"}),
        json!({"n": 20, "k": "2"}),
        json!({"n": 21, "k": "2"}),
    ]);
    let rows = jp.rows(&left, &right)?;
    let text = write(Format::Jdbc, jp.plan(), &rows, 1 << 20).unwrap();
    let v: Value = serde_json::from_str(&text).unwrap();
    let names = v["schema"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap().to_owned())
        .collect();
    Ok((names, rows))
}

// docs/specs/sql-join AC-1
#[test]
fn an_inner_join_keeps_matching_rows_and_names_columns_as_written() {
    let (names, rows) = run("select a.name, b.n from l a join r b on a.k = b.k").unwrap();
    assert_eq!(names, ["a.name", "b.n"]);
    assert_eq!(
        rows,
        [
            vec![json!("ann"), json!(10)],
            vec![json!("bob"), json!(20)],
            vec![json!("bob"), json!(21)],
        ]
    );
    // the keys may be written in either order, and `inner` and `as` are accepted
    let (_, again) = run("select a.name, b.n from l as a inner join r as b on b.k = a.k").unwrap();
    assert_eq!(again, rows);
}

// docs/specs/sql-join AC-2
#[test]
fn a_left_join_keeps_unmatched_left_rows_with_nulls() {
    let (_, rows) = run("select a.name, b.n from l a left outer join r b on a.k = b.k").unwrap();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[3], [json!("cy"), Value::Null]);
}

// docs/specs/sql-join AC-3
#[test]
fn limit_and_offset_cut_the_joined_rows() {
    let (_, rows) =
        run("select a.name, b.n from l a join r b on a.k = b.k limit 1 offset 1").unwrap();
    assert_eq!(rows, [vec![json!("bob"), json!(20)]]);
    let (_, rows) = run("select a.name, b.n from l a join r b on a.k = b.k limit 2, 1").unwrap();
    assert_eq!(rows, [vec![json!("bob"), json!(21)]]);
}

// docs/specs/sql-join AC-4
#[test]
fn what_a_join_does_not_serve_is_refused_by_name() {
    for (sql, word) in [
        (
            "select a.name from l a join r b on a.k = b.k where a.n = 1 or b.n = 1",
            "one table",
        ),
        (
            "select a.name from l a join r b on a.k = b.k where n = 1",
            "table name",
        ),
        (
            "select a.name from l a join r b on a.k = b.k where match(name, 'x')",
            "function",
        ),
        (
            "select a.name from l a join r b on a.k = b.k where abs(a.n) = 1",
            "function",
        ),
        (
            "select a.name from l a join r b on a.k = b.k order by n",
            "written with its table name",
        ),
        (
            "select a.name, b.n from l a join r b on a.k = b.k order by a.name, b.n",
            "one key",
        ),
        (
            "select a.name, b.n from l a join r b on a.k = b.k order by a.name nulls last",
            "one key",
        ),
        (
            "select a.name from l a join r b on a.k = b.k group by a.name",
            "GROUP",
        ),
        ("select * from l a join r b on a.k = b.k", "names fields"),
        (
            "select a.name as x from l a join r b on a.k = b.k",
            "names fields",
        ),
        (
            "select a.name from l a join r b on a.k = a.n",
            "equates a field of each side",
        ),
        (
            "select a.name from l a join r a on a.k = a.k",
            "different names",
        ),
        (
            "select a.name from l a join r b on a.k = b.k join m c on a.k = c.k",
            "JOIN",
        ),
    ] {
        let err = run(sql).expect_err(sql);
        assert!(err.to_json().to_string().contains(word), "{sql}: {err:?}");
    }
}

fn plan_of(sql: &str) -> oss_query::JoinPlan {
    let Statement::Select(sel) = parse(sql, &Limits::default()).unwrap() else {
        panic!("a select")
    };
    plan_join(&sel, &mapping(), &mapping(), 200).unwrap()
}

// docs/specs/sql-join AC-7
#[test]
fn a_join_reads_one_block_a_side_and_builds_no_more_rows_than_it_keeps() {
    let jp = plan_of("select a.name, b.n from l a join r b on a.k = b.k");
    assert_eq!(jp.left_body()["size"], 10_000);
    assert_eq!(jp.right_body()["size"], 10_000);
    // many to many: 300 x 300 matches on one key keep the first 200 rows only
    let side = |f: &str, n: usize| {
        hits(
            (0..n)
                .map(|i| json!({f: i, "name": "x", "k": "1"}))
                .collect(),
        )
    };
    let rows = jp.rows(&side("n", 300), &side("n", 300)).unwrap();
    assert_eq!(rows.len(), 200, "the default keeps size_limit rows");
    let limited = plan_of("select a.name, b.n from l a join r b on a.k = b.k limit 5000");
    assert_eq!(
        limited
            .rows(&side("n", 300), &side("n", 300))
            .unwrap()
            .len(),
        200,
        "an explicit LIMIT is clamped to size_limit as a plain select's is"
    );
    // a side past the block is refused
    let big = side("n", 10_000);
    let err = jp.rows(&side("n", 3), &big).expect_err("one block a side");
    assert!(err.to_json().to_string().contains("narrow it"), "{err:?}");
}

// docs/specs/sql-join AC-8
#[test]
fn tables_may_go_without_aliases_and_a_qualifier_matches_in_any_case() {
    let (names, rows) = run("select l.name, r.n from l join r on l.k = r.k").unwrap();
    assert_eq!(names, ["l.name", "r.n"]);
    assert_eq!(rows.len(), 3);
    let (names, _) = run("select A.name from l a join r b on A.k = B.k").unwrap();
    assert_eq!(names, ["A.name"]);
    // a quoted alias is an alias, and a table followed by a parenthesis is refused
    let (names, _) = run("select a.name from l a join r `b` on a.k = `b`.k").unwrap();
    assert_eq!(names, ["a.name"]);
    assert!(run("select a.name from l a join r(x) b on a.k = b.k").is_err());
    // a statement cut anywhere is an error, not a panic
    let full = "select a.name, b.n from l a left join r b on a.k = b.k and a.name = b.n limit 2, 1";
    let words: Vec<&str> = full.split(' ').collect();
    for cut in 1..words.len() {
        let _ = run(&words[..cut].join(" "));
    }
}

// docs/specs/sql-join AC-9
#[test]
fn where_conditions_go_to_the_search_of_their_side() {
    let jp = plan_of(
        "select a.name, b.n from l a join r b on a.k = b.k \
         where a.n > 3 and b.n >= 20 and not b.n = 21 and a.name in ('x') and b.k is null",
    );
    let left = jp.left_body()["query"].to_string();
    assert!(
        left.contains("\"n\"") && left.contains("\"name\""),
        "{left}"
    );
    assert!(
        !left.contains("\"k\":{") || left.contains("\"exists\""),
        "{left}"
    );
    let right = jp.right_body();
    assert_eq!(right["size"], 10_000);
    assert_eq!(right["sort"], json!([{"_doc": {"order": "asc"}}]));
    let q = right["query"].to_string();
    assert!(q.contains("\"n\"") && q.contains("exists"), "{q}");
    assert!(!q.contains("\"name\""), "the left conditions stay out: {q}");
    assert_eq!(right["_source"]["includes"], json!(["k", "n"]));
    // no right condition leaves the right body as it was
    let plain = plan_of("select a.name from l a join r b on a.k = b.k where a.n > 3");
    assert!(plain.right_body().get("query").is_none());
    assert!(plain.left_body().get("query").is_some());
    // a condition on a field neither mapping has is the planner's error
    assert!(run("select a.name from l a join r b on a.k = b.k where b.zz = 1").is_err());
}

// docs/specs/sql-join AC-10
#[test]
fn a_column_the_select_list_leaves_out_still_orders_the_rows_and_is_not_answered() {
    let (names, rows) =
        run("select a.name from l a join r b on a.k = b.k order by b.n desc").unwrap();
    assert_eq!(names, ["a.name"]);
    assert_eq!(
        rows,
        [vec![json!("bob")], vec![json!("bob")], vec![json!("ann")]]
    );
    let (names, rows) =
        run("select b.n from l a join r b on a.k = b.k order by a.name desc").unwrap();
    assert_eq!(names, ["b.n"]);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[2], vec![json!(10)]);
    // a left join: the unmatched row sorts first ascending by the right column, and the row has one cell
    let (_, rows) =
        run("select a.name from l a left join r b on a.k = b.k order by b.n asc limit 2").unwrap();
    assert_eq!(rows, [vec![json!("cy")], vec![json!("ann")]]);
}

// docs/specs/sql-join AC-10
#[test]
fn one_selected_column_orders_the_joined_rows() {
    let sql = "select a.name, b.n from l a join r b on a.k = b.k order by ";
    let (_, rows) = run(&format!("{sql}b.n desc")).unwrap();
    let n: Vec<_> = rows.iter().map(|r| r[1].clone()).collect();
    assert_eq!(n, [json!(21), json!(20), json!(10)]);
    let (_, rows) = run(&format!("{sql}a.name desc")).unwrap();
    assert_eq!(rows[0][0], json!("bob"));
    let (_, rows) = run(&format!("{sql}b.n asc limit 1, 1")).unwrap();
    assert_eq!(rows, [vec![json!("bob"), json!(20)]]);
    // a left join sorts its null rows first ascending and last descending
    let left = "select a.name, b.n from l a left join r b on a.k = b.k order by b.n ";
    let (_, rows) = run(&format!("{left}asc")).unwrap();
    assert_eq!(rows[0], vec![json!("cy"), Value::Null]);
    let (_, rows) = run(&format!("{left}desc")).unwrap();
    assert_eq!(rows[3], vec![json!("cy"), Value::Null]);
    // strings, and a mix of kinds
    let (_, rows) =
        run("select a.name, a.k from l a join r b on a.k = b.k order by a.k desc").unwrap();
    assert_eq!(rows[0][1], json!("2"));
}

// docs/specs/sql-join AC-10
#[test]
fn a_sort_needs_every_joined_row_within_one_block() {
    let jp = plan_of("select a.name, b.n from l a join r b on a.k = b.k order by b.n");
    let side = |n: usize| {
        hits(
            (0..n)
                .map(|i| json!({"n": i, "name": "x", "k": "1"}))
                .collect(),
        )
    };
    let err = jp.rows(&side(200), &side(60)).expect_err("12,000 rows");
    assert!(err.to_json().to_string().contains("narrow it"), "{err:?}");
    assert_eq!(jp.rows(&side(100), &side(99)).unwrap().len(), 200);
}

// docs/specs/sql-join AC-10
#[test]
fn sort_ties_and_kinds_keep_the_join_order_and_compare_as_values() {
    let jp = plan_of("select a.name, a.k from l a left join r b on a.k = b.k order by a.k");
    let left = hits(vec![
        json!({"name": "x0"}),
        json!({"name": "x1", "k": "a b"}),
        json!({"name": "x2", "k": "a"}),
        json!({"name": "x3", "k": "a"}),
        json!({"name": "x4"}),
        json!({"name": "x5"}),
    ]);
    let rows = jp.rows(&left, &hits(vec![])).unwrap();
    let names: Vec<_> = rows.iter().map(|r| r[0].as_str().unwrap()).collect();
    assert_eq!(
        names,
        ["x0", "x4", "x5", "x2", "x3", "x1"],
        "nulls first, ties in join order"
    );
    let jp = plan_of("select a.name, a.k from l a left join r b on a.k = b.k order by a.k desc");
    let rows = jp.rows(&left, &hits(vec![])).unwrap();
    let names: Vec<_> = rows.iter().map(|r| r[0].as_str().unwrap()).collect();
    assert_eq!(
        names,
        ["x1", "x2", "x3", "x0", "x4", "x5"],
        "nulls last, ties in join order"
    );
}

// docs/specs/sql-join AC-10
#[test]
fn a_sort_over_exactly_one_block_of_rows_is_served() {
    let jp = plan_of("select a.name, b.n from l a join r b on a.k = b.k order by b.n");
    let side = |n: usize| {
        hits(
            (0..n)
                .map(|i| json!({"n": i, "name": "x", "k": "1"}))
                .collect(),
        )
    };
    assert_eq!(
        jp.rows(&side(99), &side(101)).unwrap().len(),
        200,
        "9,999 rows"
    );
    assert!(jp.rows(&side(100), &side(100)).is_err(), "10,000 rows");
}
