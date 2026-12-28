//! Tests of parser branches the other tests of `pit`, `range` and the source's keys leave
//! unread; compiled only under `#[cfg(test)]`.

use super::parse_chunks;
use super::query::Query;
use crate::date::DateFormat;

fn reason(body: &str) -> String {
    match parse_chunks([body.as_bytes()]) {
        Err(e) => e.into_failure().reason,
        Ok(s) => panic!("parsed {s:?}"),
    }
}

#[test]
fn a_pit_takes_a_string_id_and_a_string_or_null_keep_alive() {
    let pit = |inner: &str| {
        parse_chunks([format!(r#"{{"pit":{{{inner}}}}}"#).as_bytes()])
            .expect("parses")
            .pit
            .expect("a pit")
    };
    let got = pit(r#""id":"a","keep_alive":"1m""#);
    assert_eq!(
        (got.id.as_str(), got.keep_alive.as_deref()),
        ("a", Some("1m"))
    );
    assert_eq!(pit(r#""id":"a","keep_alive":null"#).keep_alive, None);
    assert_eq!(pit(r#""id":"a""#).keep_alive, None);
}

#[test]
fn a_pit_names_what_it_does_not_take() {
    let body = |inner: &str| format!(r#"{{"pit":{{{inner}}}}}"#);
    let a = reason(&body(r#""id":"a","x":"s""#));
    assert!(a.contains("[pit] unknown field [x]"), "{a}");
    let b = reason(&body(r#""id":5"#));
    assert!(b.contains("[pit] id doesn't support values of type"), "{b}");
    let c = reason(&body(r#""id":"a","keep_alive":5"#));
    assert!(
        c.contains("[pit] keep_alive doesn't support values of type"),
        "{c}"
    );
    let d = reason(&body(r#""id":"a","keep_alive":true"#));
    assert!(
        d.contains("[pit] keep_alive doesn't support values of type"),
        "{d}"
    );
    let e = reason(&body(r#""id":{}"#));
    assert!(
        e.contains("[pit] [id] doesn't support values of this type"),
        "{e}"
    );
    let f = reason(&body(r#""keep_alive":"1m""#));
    assert!(f.contains("[pit] Required [id]"), "{f}");
}

fn range(inner: &str) -> Result<Query, String> {
    let body = format!(r#"{{"query":{{"range":{{"f":{{{inner}}}}}}}}}"#);
    parse_chunks([body.as_bytes()])
        .map(|s| s.query.expect("a query"))
        .map_err(|e| e.into_failure().reason)
}

#[test]
fn a_range_may_carry_a_name_and_a_relation_and_refuses_a_second_bound() {
    assert!(range(r#""gte":1,"_name":"r""#).is_ok());
    // docs/specs/query-range-relation AC-1: a relation is read and, off a range field, changes nothing.
    for relation in ["within", "CONTAINS", "Intersects"] {
        let with = range(&format!(r#""gte":1,"relation":"{relation}""#));
        assert_eq!(with, range(r#""gte":1"#), "{relation}");
    }
    for (relation, said) in [
        (
            r#""disjoint""#,
            "[range] query does not support relation [disjoint]",
        ),
        (r#""near""#, "near is not a valid relation"),
        ("7", "7 is not a valid relation"),
        ("null", "Can't get text on a VALUE_NULL at 1:44"),
        (r#"{"x":1}"#, "Can't get text on a START_OBJECT at 1:44"),
        (r#"["within"]"#, "Can't get text on a START_ARRAY at 1:44"),
    ] {
        let e = range(&format!(r#""gte":1,"relation":{relation}"#)).expect_err("refused");
        assert_eq!(e, said, "{relation}");
    }
    // a bound given twice, in either spelling, is refused
    assert!(range(r#""gt":1,"gte":2"#).is_err());
    assert!(range(r#""from":1,"gt":2"#).is_err());
    assert!(range(r#""gt":1,"include_lower":true"#).is_err());
    assert!(range(r#""lt":1,"lte":2"#).is_err());
    assert!(range(r#""to":1,"lt":2"#).is_err());
    assert!(range(r#""lt":1,"include_upper":true"#).is_err());
    // one of each is fine
    assert!(range(r#""gt":1,"lt":9"#).is_ok());
}

#[test]
fn a_range_format_and_zone_mark_the_date_as_named() {
    let date = |inner: &str| match range(inner).expect("parses") {
        Query::Range { date, .. } => date,
        other => panic!("{other:?}"),
    };
    let by_format = date(r#""gte":"2020","format":"epoch_millis""#);
    assert!(by_format.named);
    assert_eq!(by_format.format, DateFormat::Epoch);
    assert!(date(r#""gte":"2020","time_zone":"+01:00""#).named);
    assert!(!date(r#""gte":1"#).named);
}

#[test]
fn a_source_reads_its_version_and_sequence_flags_and_the_named_scores_flag() {
    let flags = |inner: &str| parse_chunks([inner.as_bytes()]).expect("parses");
    let on = flags(r#"{"version":true,"seq_no_primary_term":true}"#);
    assert!(on.version && on.seq_no_primary_term);
    let off = flags(r#"{"version":false,"seq_no_primary_term":false}"#);
    assert!(!off.version && !off.seq_no_primary_term);
    assert!(
        flags(r#"{"include_named_queries_score":true}"#)
            .query
            .is_none()
    );
    let said = reason(r#"{"include_named_queries_score":"x"}"#);
    assert!(!said.is_empty());
    for key in [
        "version",
        "seq_no_primary_term",
        "include_named_queries_score",
    ] {
        let said = reason(&format!(r#"{{"{key}":null}}"#));
        assert!(said.contains(key), "{key}: {said}");
    }
}
