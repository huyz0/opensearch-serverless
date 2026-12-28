//! docs/specs/ppl-join AC-2 to AC-5.

#![allow(clippy::disallowed_methods)]

use oss_query::{Format, JoinPlan, Limits, Mapping, parse_ppl, plan_join, write};
use serde_json::{Value, json};

fn left() -> Mapping {
    Mapping::from_json(&json!({"properties": {
        "name": {"type": "keyword"}, "age": {"type": "integer"}, "city": {"type": "keyword"}}}))
    .unwrap()
}

fn right() -> Mapping {
    Mapping::from_json(&json!({"properties": {
        "name": {"type": "keyword"}, "n": {"type": "integer"}, "age": {"type": "long"}}}))
    .unwrap()
}

fn planned(ppl: &str, cap: usize) -> Result<JoinPlan, oss_query::Error> {
    plan_join(&parse_ppl(ppl, &Limits::default())?, &left(), &right(), cap)
}

fn answer(docs: &[Value]) -> Value {
    let hits: Vec<Value> = docs.iter().map(|d| json!({"_source": d})).collect();
    json!({"hits": {"total": {"value": hits.len()}, "hits": hits}})
}

fn run(ppl: &str, l: &[Value], r: &[Value]) -> Value {
    let p = planned(ppl, 10).unwrap();
    let rows = p.rows(&answer(l), &answer(r)).unwrap();
    let out = write(Format::Jdbc, p.plan(), &rows, 1 << 16).unwrap();
    serde_json::from_str(&out).unwrap()
}

const JOIN: &str = "source=t | join left=l right=r on l.name = r.name o | fields l.name, r.n";

fn people() -> Vec<Value> {
    vec![
        json!({"name": "ann", "age": 1}),
        json!({"name": "bob", "age": 2}),
        json!({"age": 3}),
    ]
}

// AC-2
#[test]
fn each_side_asks_for_its_keys_and_the_columns_kept_in_one_page() {
    let p = planned(JOIN, 100).unwrap();
    assert_eq!(p.right_index(), "o");
    assert_eq!(p.right_body()["size"], 101);
    assert_eq!(p.right_body()["_source"]["includes"], json!(["name", "n"]));
    assert_eq!(p.left_body()["size"], 101);
    assert_eq!(p.left_body()["_source"]["includes"], json!(["name"]));
}

// AC-3
#[test]
fn an_inner_join_keeps_matches_in_left_order_and_expands_duplicates() {
    let right = [
        json!({"name": "bob", "n": 5}),
        json!({"name": "ann", "n": 1}),
        json!({"name": "ann", "n": 2}),
    ];
    let v = run(JOIN, &people(), &right);
    assert_eq!(v["datarows"], json!([["ann", 1], ["ann", 2], ["bob", 5]]));
    assert_eq!(v["schema"][0]["name"], "name");
    assert_eq!(v["schema"][1]["type"], "int");
}

// AC-3
#[test]
fn a_left_join_keeps_the_rows_that_match_nothing_and_a_null_key_matches_nothing() {
    let q = "source=t | join type=left left=l right=r on l.name = r.name o | fields l.name, r.n";
    let right = [json!({"name": "ann", "n": 1}), json!({"n": 9})];
    let v = run(q, &people(), &right);
    assert_eq!(
        v["datarows"],
        json!([["ann", 1], ["bob", null], [null, null]])
    );
}

// AC-3
#[test]
fn head_after_a_join_slices_the_joined_rows() {
    let q = format!("{JOIN} | head 1 from 1");
    let right = [
        json!({"name": "ann", "n": 1}),
        json!({"name": "bob", "n": 2}),
    ];
    assert_eq!(run(&q, &people(), &right)["datarows"], json!([["bob", 2]]));
}

// AC-3
#[test]
fn a_lookup_answers_a_row_per_match_and_a_shared_name_takes_the_other_value_when_found() {
    let q = "source=t | lookup o name | fields name, n, age";
    let right = [
        json!({"name": "ann", "n": 1, "age": 90}),
        json!({"name": "ann", "n": 2, "age": 91}),
    ];
    let v = run(q, &people(), &right);
    assert_eq!(
        v["datarows"],
        json!([
            ["ann", 1, 90],
            ["ann", 2, 91],
            ["bob", null, 2],
            [null, null, 3]
        ])
    );
}

// AC-4
#[test]
fn a_side_past_one_page_is_a_400_and_a_head_before_the_join_lifts_the_left_check() {
    let p = planned(JOIN, 2).unwrap();
    let three = [
        json!({"name": "a"}),
        json!({"name": "b"}),
        json!({"name": "c"}),
    ];
    assert!(p.rows(&answer(&three), &answer(&[])).is_err());
    assert!(p.rows(&answer(&three[..2]), &answer(&[])).is_ok());
    assert!(p.rows(&answer(&[]), &answer(&three)).is_err());
    assert!(p.rows(&answer(&[]), &answer(&three[..2])).is_ok());
    let h = planned(
        "source=t | head 3 | join left=l right=r on l.name = r.name o | fields l.name, r.n",
        2,
    )
    .unwrap();
    assert!(h.rows(&answer(&three), &answer(&[])).is_ok());
}

// AC-5
#[test]
fn what_a_join_cannot_serve_is_a_400() {
    for q in [
        "source=t | join left=l right=r on l.name = r.name o",
        "source=t | join on l.name = r.name o | fields name",
        "source=t | join left=l right=r on name = name o | fields l.name",
        "source=t | join type=right left=l right=r on l.name = r.name o | fields l.name",
        "source=t | join left=l right=r on l.name = r.name o | where age > 1",
        "source=t | join left=l right=r on l.name = r.name o | fields - l.name",
        "source=t | stats count() by city | join left=l right=r on l.city = r.name o | fields l.city",
        "source=t | join left=l right=r on l.name = r.name o | fields name",
        "source=t | join left=l right=r on l.name = r.zzz o | fields l.name",
        "source=t | join left=l right=r on l.a = r.b and l.c = r.d and l.e = r.f and l.g = r.h and l.i = r.j o | fields l.name",
        "source=t | lookup o name replace n | fields name",
    ] {
        assert!(
            parse_ppl(q, &Limits::default()).is_err() || planned(q, 10).is_err(),
            "{q}"
        );
    }
}

// AC-5
#[test]
fn a_plain_plan_of_a_join_is_refused() {
    let sel = parse_ppl(JOIN, &Limits::default()).unwrap();
    assert!(oss_query::plan(&sel, &left(), 10).is_err());
}

// AC-5
#[test]
fn a_join_after_a_command_that_shapes_the_rows_and_a_command_after_it_are_a_parse_error() {
    let on = "join left=l right=r on l.name = r.name o | fields l.name";
    for q in [
        format!("source=t | dedup name | {on}"),
        format!("source=t | stats count() by city | {on}"),
        format!("source=t | streamstats count() as c | {on}"),
        format!("source=t | fillnull value=0 age | {on}"),
        format!("source=t | flatten address | {on}"),
        format!("source=t | fields name | {on}"),
        format!("source=t | {on} | where age > 1"),
        format!("source=t | {on} | sort name"),
        format!("source=t | {on} | stats count()"),
    ] {
        assert!(parse_ppl(&q, &Limits::default()).is_err(), "{q}");
    }
}

// AC-3
#[test]
fn an_explicit_inner_type_is_taken_and_an_unknown_alias_is_not_a_side() {
    let inner = "source=t | join type=inner left=l right=r on l.name = r.name o | fields l.name";
    assert!(parse_ppl(inner, &Limits::default()).is_ok());
    let stray = "source=t | join left=l right=r on l.name = r.name o | fields l.name, z.n";
    assert!(planned(stray, 10).is_err());
}

// AC-3
#[test]
fn exactly_four_keys_are_taken_and_five_are_not() {
    let pairs = |n: usize| {
        (0..n)
            .map(|i| format!("l.k{i} = r.k{i}"))
            .collect::<Vec<_>>()
            .join(" and ")
    };
    let join = |n: usize| {
        format!(
            "source=t | join left=l right=r on {} o | fields l.name",
            pairs(n)
        )
    };
    assert!(parse_ppl(&join(4), &Limits::default()).is_ok());
    assert!(parse_ppl(&join(5), &Limits::default()).is_err());
    let lookup = |n: usize| {
        let keys: Vec<String> = (0..n).map(|i| format!("k{i}")).collect();
        format!("source=t | lookup o {} | fields name", keys.join(", "))
    };
    assert!(parse_ppl(&lookup(4), &Limits::default()).is_ok());
    assert!(parse_ppl(&lookup(5), &Limits::default()).is_err());
}
