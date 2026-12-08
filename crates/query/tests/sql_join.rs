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
            "select a.name from l a join r b on a.k = b.k where a.n = 1",
            "WHERE",
        ),
        (
            "select a.name from l a join r b on a.k = b.k order by a.name",
            "ORDER",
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
    let (names, _) = run("select `a`.name from l `a` join r b on `a`.k = b.k").unwrap();
    assert_eq!(names, ["a.name"]);
    assert!(run("select a.name from l a join r(x) b on a.k = b.k").is_err());
    // a statement cut anywhere is an error, not a panic
    let full = "select a.name, b.n from l a left join r b on a.k = b.k and a.name = b.n limit 2, 1";
    let words: Vec<&str> = full.split(' ').collect();
    for cut in 1..words.len() {
        let _ = run(&words[..cut].join(" "));
    }
}
