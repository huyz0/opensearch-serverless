//! Tests of the `rank_feature` query's parser; compiled only under
//! `#[cfg(test)]`. Its scores are tested end to end in
//! crates/node/tests/it/rank_feature.rs.

use super::*;
use crate::dsl::Query;
use crate::dsl::parse_chunks;

fn parsed(body: &str) -> Result<Query, Failure> {
    parse_chunks([format!(r#"{{"query":{{"rank_feature":{body}}}}}"#).as_bytes()])
        .map(|s| s.query.expect("a query"))
        .map_err(|e| e.into_failure())
}

fn rf(body: &str) -> (RankFeature, f32) {
    match parsed(body) {
        Ok(Query::More(m)) => match *m {
            More::RankFeature(q, boost) => (*q, boost),
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    }
}

fn refused(body: &str) -> Failure {
    match parsed(body) {
        Err(f) => f,
        Ok(q) => panic!("parsed {q:?}"),
    }
}

// docs/specs/field-rank-feature AC-3
#[test]
fn each_function_is_read_with_java_s_defaults() {
    let f = |body: &str| rf(body).0.function;
    assert_eq!(f(r#"{"field":"pr"}"#), Function::Saturation(None));
    assert_eq!(
        f(r#"{"field":"pr","saturation":{}}"#),
        Function::Saturation(None)
    );
    assert_eq!(
        f(r#"{"field":"pr","saturation":{"pivot":"2.5"}}"#),
        Function::Saturation(Some(2.5))
    );
    assert_eq!(
        f(r#"{"field":"pr","log":{"scaling_factor":4}}"#),
        Function::Log(4.0)
    );
    assert_eq!(
        f(r#"{"field":"pr","sigmoid":{"exponent":0.5,"pivot":7}}"#),
        Function::Sigmoid(7.0, 0.5)
    );
    assert_eq!(f(r#"{"linear":{},"field":"pr"}"#), Function::Linear);
    let (q, boost) = rf(r#"{"field":"a.b","boost":3}"#);
    assert_eq!((q.field.as_str(), boost), ("a.b", 3.0));
    let named = parsed(r#"{"field":"pr","_name":"n"}"#).expect("named");
    assert!(matches!(named, Query::Named(..)), "{named:?}");
}

// docs/specs/field-rank-feature AC-3
#[test]
fn malformed_queries_are_refused_with_java_s_messages() {
    let f = refused(r#"{"saturation":{}}"#);
    assert_eq!(
        (f.kind, f.reason.as_str()),
        ("illegal_argument_exception", "Required [field]")
    );
    let f = refused(r#"{"field":"pr","log":{"scaling_factor":2},"linear":{}}"#);
    assert_eq!(
        (f.kind, f.reason.as_str()),
        (
            "x_content_parse_exception",
            "Failed to build [feature] after last required field arrived"
        )
    );
    assert_eq!(
        f.cause.expect("caused by").reason,
        "Can only specify one of [log], [saturation], [sigmoid] and [linear]"
    );
    let f = refused(r#"{"field":"pr","pivot":1}"#);
    assert!(
        f.reason.ends_with("[feature] unknown field [pivot]"),
        "{f:?}"
    );
    let f = refused(r#"{"field":"pr","log":{}}"#);
    assert!(
        f.reason.ends_with("[feature] failed to parse field [log]"),
        "{f:?}"
    );
    assert_eq!(
        f.cause.expect("caused by").reason,
        "Required [scaling_factor]"
    );
    let f = refused(r#"{"field":"pr","sigmoid":{"pivot":1}}"#);
    assert_eq!(f.cause.expect("caused by").reason, "Required [exponent]");
    let f = refused(r#"{"field":"pr","linear":{"x":1}}"#);
    assert!(
        f.cause
            .expect("caused by")
            .reason
            .ends_with("[linear] unknown field [x]")
    );
    let f = refused(r#"{"field":"pr","saturation":{"pivot":true}}"#);
    let cause = f.cause.expect("caused by");
    assert!(
        cause
            .reason
            .ends_with("[saturation] pivot doesn't support values of type: VALUE_BOOLEAN"),
        "{cause:?}"
    );
    let f = refused(r#"{"field":1}"#);
    assert!(
        f.reason
            .ends_with("[feature] field doesn't support values of type: VALUE_NUMBER"),
        "{f:?}"
    );
    let f = refused(r#"{"field":"pr","_name":null}"#);
    assert!(
        f.reason
            .ends_with("[feature] _name doesn't support values of type: VALUE_NULL"),
        "{f:?}"
    );
    let f = refused(r#"{"field":"pr","linear":null}"#);
    assert!(
        f.reason
            .ends_with("[feature] linear doesn't support values of type: VALUE_NULL"),
        "{f:?}"
    );
}
