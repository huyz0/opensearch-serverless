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
