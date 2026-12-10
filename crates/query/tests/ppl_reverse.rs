//! docs/specs/ppl-reverse: `reverse` flips the sort and is nothing without one; `table` is
//! `fields`. Provisional (hand-written); the rows are held by `recorded_ppl.rs`.

mod common;

use oss_query::{Limits, parse_ppl, plan};
use serde_json::Value;

fn body(q: &str) -> Result<Value, oss_query::Error> {
    let sel = parse_ppl(q, &Limits::default())?;
    Ok(plan(&sel, &common::mapping(), 200)?.body().clone())
}

#[test]
fn reverse_flips_every_key_of_the_sort() {
    let asc = body("source=accounts | sort age | reverse").unwrap();
    let desc = body("source=accounts | sort - age").unwrap();
    assert_eq!(asc["sort"], desc["sort"]);
    let back = body("source=accounts | sort - age | reverse").unwrap();
    assert_eq!(
        back["sort"],
        body("source=accounts | sort age").unwrap()["sort"]
    );
    let two = body("source=accounts | sort age, - firstname | reverse").unwrap();
    assert_eq!(
        two["sort"],
        body("source=accounts | sort - age, firstname").unwrap()["sort"]
    );
    let twice = body("source=accounts | sort age | reverse | reverse").unwrap();
    assert_eq!(
        twice["sort"],
        body("source=accounts | sort age").unwrap()["sort"]
    );
}

#[test]
fn reverse_is_nothing_without_a_sort_and_follows_a_where() {
    let plain = body("source=accounts | fields firstname | reverse").unwrap();
    assert_eq!(plain, body("source=accounts | fields firstname").unwrap());
    let kept = body("source=accounts | where age > 26 | sort age | reverse | head 2").unwrap();
    assert_eq!(kept["size"], 2);
}

#[test]
fn reverse_after_a_head_turns_around_the_rows_the_head_kept() {
    for q in [
        "source=accounts | sort age | head 2 | reverse",
        "source=accounts | sort age | head 2 from 1 | reverse",
    ] {
        let p = plan(
            &parse_ppl(q, &Limits::default()).unwrap(),
            &common::mapping(),
            200,
        )
        .unwrap();
        let asc = body(&q.replace(" | reverse", "")).unwrap();
        assert_eq!(p.body(), &asc, "{q}: the search is the head's own");
        let answer = serde_json::json!({"hits": {"hits": [
            {"_source": {"age": 1}}, {"_source": {"age": 2}}]}});
        let rows = oss_query::rows(&p, &answer).unwrap();
        assert_eq!(rows.len(), 2, "{q}");
        assert_eq!(
            rows[0][p.columns().iter().position(|c| c.name() == "age").unwrap()],
            2,
            "{q}"
        );
    }
    // twice is the head's own order again
    let p = plan(
        &parse_ppl(
            "source=accounts | sort age | head 2 | reverse | reverse",
            &Limits::default(),
        )
        .unwrap(),
        &common::mapping(),
        200,
    )
    .unwrap();
    let answer =
        serde_json::json!({"hits": {"hits": [{"_source": {"age": 1}}, {"_source": {"age": 2}}]}});
    let rows = oss_query::rows(&p, &answer).unwrap();
    let at = p.columns().iter().position(|c| c.name() == "age").unwrap();
    assert_eq!(rows[0][at], 1);
}

#[test]
fn reverse_of_a_head_refuses_what_follows_it_by_name() {
    for (q, word) in [
        (
            "source=accounts | sort age | head 2 | reverse | head 1",
            "after a reverse of a head",
        ),
        (
            "source=accounts | sort age | head 2 | reverse | sort age",
            "after a reverse of a head",
        ),
        (
            "source=accounts | stats count() by firstname | sort firstname | head 2 | reverse",
            "beside stats",
        ),
    ] {
        let err = body(q).unwrap_err();
        assert_eq!(err.status(), 400, "{q}");
        assert!(err.details().contains(word), "{q}: {}", err.details());
    }
}

#[test]
fn table_is_fields() {
    assert_eq!(
        body("source=accounts | table firstname, age").unwrap(),
        body("source=accounts | fields firstname, age").unwrap()
    );
}

#[test]
fn sort_takes_an_explicit_plus_and_a_renamed_key() {
    assert_eq!(
        body("source=accounts | sort + age").unwrap()["sort"],
        body("source=accounts | sort age").unwrap()["sort"]
    );
    assert_eq!(
        body("source=accounts | rename age as years | sort years").unwrap()["sort"],
        body("source=accounts | sort age").unwrap()["sort"]
    );
}

#[test]
fn where_after_stats_keeps_the_buckets_that_pass() {
    let answer = serde_json::json!({"aggregations": {"composite_buckets": {"buckets": [
        {"key": {"city": "x"}, "doc_count": 3, "count(*)": {"value": 3}},
        {"key": {"city": "y"}, "doc_count": 1, "count(*)": {"value": 1}}]}}});
    for q in [
        "source=t | stats count() as c by city | where c > 1",
        "source=t | stats count() by city | where `count()` > 1",
        "source=t | stats count() by city | where count() > 1",
        "source=t | stats count() as c by city | where c > 1 | sort c",
    ] {
        let sel = parse_ppl(q, &Limits::default()).unwrap();
        let p = plan(&sel, &common::mapping(), 200).unwrap();
        let rows = oss_query::rows(&p, &answer).unwrap();
        assert_eq!(
            rows,
            vec![vec![serde_json::json!(3), serde_json::json!("x")]],
            "{q}"
        );
    }
}

#[test]
fn where_after_stats_refuses_what_it_cannot_compare() {
    for (q, said) in [
        (
            "source=t | stats count() as c by city | where c > null",
            "comparisons of an aggregate or a group field",
        ),
        (
            "source=t | stats count() as c by city | where c > 1 or c < 5",
            "comparisons of an aggregate or a group field",
        ),
    ] {
        let err = body(q).map(|_| ()).unwrap_err();
        assert_eq!(err.status(), 400, "{q}");
        assert!(err.details().contains(said), "{q}: {}", err.details());
    }
    let ok = body("source=t | stats count() as c by city | where c > 1 | sort c");
    assert!(ok.is_ok());
}

#[test]
fn where_after_stats_joins_aggregate_and_group_conditions_with_and() {
    let answer = serde_json::json!({"aggregations": {"composite_buckets": {"buckets": [
        {"key": {"city": "x"}, "doc_count": 3, "count(*)": {"value": 3}},
        {"key": {"city": "y"}, "doc_count": 2, "count(*)": {"value": 2}},
        {"key": {"city": "z"}, "doc_count": 1, "count(*)": {"value": 1}}]}}});
    let rows = |q: &str| {
        let sel = parse_ppl(q, &Limits::default()).unwrap();
        let p = plan(&sel, &common::mapping(), 200).unwrap();
        oss_query::rows(&p, &answer).unwrap()
    };
    let row = |c: u64, city: &str| vec![serde_json::json!(c), serde_json::json!(city)];
    // Two comparisons of aggregates must both hold, in one where or in two.
    for q in [
        "source=t | stats count() as c by city | where c > 1 and c < 3",
        "source=t | stats count() as c by city | where c > 1 | where c < 3",
    ] {
        assert_eq!(rows(q), vec![row(2, "y")], "{q}");
    }
    // A group field filters the rows before they are grouped.
    let q = "source=t | stats count() as c by city | where city = 'x' and c > 1";
    let b = body(q).unwrap();
    assert!(b["query"].to_string().contains("\"x\""), "{}", b["query"]);
    // The fake answer is not narrowed by the query, so only the aggregate test shows.
    assert_eq!(rows(q), vec![row(3, "x"), row(2, "y")]);
    // The group test comes after the aggregate one, and may be a negation.
    let q = "source=t | stats count() as c by city | where c >= 1 and city != 'x'";
    assert!(body(q).unwrap()["query"].to_string().contains("must_not"));
}

#[test]
fn where_over_an_eval_column_compares_its_expression_as_a_script() {
    let b = body("source=t | eval x = age + 1 | where x > 30 | fields age, x").unwrap();
    let q = b["query"].to_string();
    assert!(q.contains("script") && q.contains("params"), "{q}");
    assert!(q.contains("30"), "{q}");
    let both = body("source=t | eval x = age + 1 | where x > 30 and age < 50").unwrap();
    assert!(
        both["query"].to_string().contains("range"),
        "{}",
        both["query"]
    );
    let plain = body("source=t | where age > 30").unwrap();
    assert!(!plain["query"].to_string().contains("script"));
    for q in [
        "source=t | eval x = age + 1 | where x in (1, 2)",
        "source=t | eval x = age + 1 | where isnull(x)",
        "source=t | eval x = age + 1 | where x between 1 and 3",
        "source=t | eval x = age + 1 | where like(x, 'a%')",
    ] {
        let err = body(q).unwrap_err();
        assert_eq!(err.status(), 400, "{q}");
        assert!(
            err.details().contains("made by eval"),
            "{q}: {}",
            err.details()
        );
    }
    for q in [
        "source=t | eval x = age + 1 | where age in (1, 2)",
        "source=t | eval x = age + 1 | where age between 1 and 3",
        "source=t | eval x = age + 1 | where isnull(age)",
    ] {
        assert!(body(q).is_ok(), "{q}");
    }
}
