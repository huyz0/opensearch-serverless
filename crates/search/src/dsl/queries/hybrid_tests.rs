//! Tests of the `hybrid` parser; compiled only under `#[cfg(test)]`.

use super::*;
use crate::dsl::parse_chunks;
use crate::failure::Failure;

const M: &str = r#"{"match":{"t":"apple"}}"#;

fn parse(body: &str) -> Result<hybrid::Hybrid, Failure> {
    match parse_chunks([format!(r#"{{"query":{body}}}"#).as_bytes()]) {
        Ok(s) => match s.query {
            Some(Query::More(m)) => match *m {
                More::Hybrid(h) => Ok(*h),
                other => panic!("parsed {other:?}"),
            },
            other => panic!("parsed {other:?}"),
        },
        Err(e) => Err(e.into_failure()),
    }
}

fn refused(body: &str) -> String {
    let mut f = parse(body).expect_err("refused");
    while let Some(cause) = f.cause.take() {
        f = *cause;
    }
    f.reason
}

#[test]
fn queries_a_filter_and_a_depth_parse() {
    let h = parse(&format!(
        r#"{{"hybrid":{{"queries":[{M},{M}],"filter":{{"term":{{"a":"b"}}}},"pagination_depth":7}}}}"#
    ))
    .expect("parses");
    assert_eq!(h.queries.len(), 2);
    assert!(h.filter.is_some());
    assert_eq!(h.pagination_depth, Some(7));
}

#[test]
fn a_single_object_is_one_sub_query() {
    let h = parse(&format!(r#"{{"hybrid":{{"queries":{M}}}}}"#)).expect("parses");
    assert_eq!(h.queries.len(), 1);
}

#[test]
fn five_sub_queries_are_the_most() {
    let five = [M; 5].join(",");
    assert_eq!(
        parse(&format!(r#"{{"hybrid":{{"queries":[{five}]}}}}"#))
            .expect("parses")
            .queries
            .len(),
        5
    );
    let six = [M; 6].join(",");
    let f = parse(&format!(r#"{{"hybrid":{{"queries":[{six}]}}}}"#)).expect_err("refused");
    assert_eq!(
        f.reason,
        "Number of sub-queries exceeds maximum supported by [hybrid] query"
    );
}

#[test]
fn queries_are_required_and_a_field_must_be_known() {
    assert_eq!(
        refused(r#"{"hybrid":{}}"#),
        "[hybrid] requires 'queries' field with at least one clause"
    );
    assert_eq!(
        refused(&format!(r#"{{"hybrid":{{"queries":[{M}],"foo":1}}}}"#)),
        "Field is not supported by [hybrid] query"
    );
    assert_eq!(
        refused(r#"{"hybrid":{"queries":[]}}"#),
        "[_na] query malformed, must start with start_object"
    );
}

#[test]
fn the_depth_is_not_negative_and_a_zero_one_waits_for_the_shard() {
    assert_eq!(
        refused(&format!(
            r#"{{"hybrid":{{"queries":[{M}],"pagination_depth":-1}}}}"#
        )),
        "[hybrid] query [pagination_depth] must not be negative"
    );
    let h = parse(&format!(
        r#"{{"hybrid":{{"queries":[{M}],"pagination_depth":0}}}}"#
    ))
    .expect("parses");
    assert_eq!(h.pagination_depth, Some(0));
}

#[test]
fn it_is_the_top_level_query_and_nothing_inside_one() {
    let only = "the [hybrid] query is only supported as the top-level query of a search";
    assert_eq!(
        refused(&format!(
            r#"{{"bool":{{"must":[{{"hybrid":{{"queries":[{M}]}}}}]}}}}"#
        )),
        only
    );
    assert_eq!(
        refused(&format!(
            r#"{{"hybrid":{{"queries":[{{"hybrid":{{"queries":[{M}]}}}}]}}}}"#
        )),
        only
    );
}

#[test]
fn an_unknown_field_is_reported_where_its_value_ends() {
    let f = parse(&format!(r#"{{"hybrid":{{"queries":[{M}],"foo":1}}}}"#)).expect_err("refused");
    let col = f
        .root()
        .meta
        .iter()
        .find(|(k, _)| *k == "col")
        .map(|(_, v)| format!("{v:?}"));
    assert_eq!(col.as_deref(), Some("Int(63)"));
}
