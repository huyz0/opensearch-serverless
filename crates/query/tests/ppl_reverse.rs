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
fn reverse_after_a_head_that_followed_a_sort_is_refused() {
    for q in [
        "source=accounts | sort age | head 2 | reverse",
        "source=accounts | sort age | head 2 from 1 | reverse",
    ] {
        let err = body(q).unwrap_err();
        assert_eq!(err.status(), 400, "{q}");
        assert!(err.details().contains("reverse"), "{q}: {}", err.details());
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
fn where_after_stats_is_one_comparison_of_an_aggregate() {
    for q in [
        "source=t | stats count() as c by city | where c > 1 and c < 5",
        "source=t | stats count() as c by city | where city = 'x'",
        "source=t | stats count() as c by city | where c > 1 | where c < 5",
        "source=t | stats count() as c by city | where c > null",
    ] {
        let err = body(q).map(|_| ()).unwrap_err();
        assert_eq!(err.status(), 400, "{q}");
    }
    let and = body("source=t | stats count() as c by city | where c > 1 and c < 5").unwrap_err();
    assert!(
        and.details().contains("one comparison"),
        "{}",
        and.details()
    );
    let ok = body("source=t | stats count() as c by city | where c > 1 | sort c");
    assert!(ok.is_ok());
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
