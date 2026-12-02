//! Tests of the span queries' parsers; compiled only under `#[cfg(test)]`.

use super::*;
use crate::dsl::parse_chunks;
use crate::failure::Failure;

fn parsed(query: &str) -> Result<More, Failure> {
    match parse_chunks([format!(r#"{{"query":{query}}}"#).as_bytes()]) {
        Ok(s) => match s.query {
            Some(Query::More(m)) => Ok(*m),
            other => panic!("parsed {other:?}"),
        },
        Err(e) => Err(e.into_failure()),
    }
}

fn span(query: &str) -> (Span, f32) {
    match parsed(query) {
        Ok(More::Span(s, boost)) => (*s, boost),
        other => panic!("{query}: {other:?}"),
    }
}

fn refused(query: &str, kind: &str, reason: &str) -> Failure {
    let f = match parsed(query) {
        Err(f) => f,
        Ok(m) => panic!("{query}: parsed {m:?}"),
    };
    assert_eq!(f.kind, kind, "{query}: {f:?}");
    assert!(f.reason.contains(reason), "{query}: {f:?}");
    f
}

fn t(field: &str, value: &str) -> Span {
    Span::Term(field.into(), Value::Str(value.into()))
}

#[test]
fn every_span_query_is_read_with_opensearch_s_defaults() {
    assert_eq!(span(r#"{"span_term":{"f":"a"}}"#), (t("f", "a"), 1.0));
    assert_eq!(
        span(r#"{"span_term":{"f":{"value":"a","boost":2}}}"#),
        (t("f", "a"), 2.0)
    );
    assert_eq!(span(r#"{"span_term":{"f":{"term":"a"}}}"#).0, t("f", "a"));
    assert_eq!(
        span(r#"{"span_term":{"f":5}}"#).0,
        Span::Term("f".into(), Value::Number("5".into()))
    );
    let near = r#"{"span_near":{"clauses":[{"span_term":{"f":"a"}},{"span_gap":{"f":2}},
        {"span_term":{"f":"b"}}],"slop":"3","in_order":false,"boost":2}}"#;
    assert_eq!(
        span(near),
        (
            Span::Near {
                clauses: vec![t("f", "a"), Span::Gap("f".into(), 2), t("f", "b")],
                slop: 3,
                in_order: false
            },
            2.0
        )
    );
    // `slop` defaults to 0 and `in_order` to true.
    let (s, _) = span(r#"{"span_near":{"clauses":[{"span_term":{"f":"a"}}]}}"#);
    assert_eq!(
        s,
        Span::Near {
            clauses: vec![t("f", "a")],
            slop: 0,
            in_order: true
        }
    );
    assert_eq!(
        span(r#"{"span_or":{"clauses":[{"span_term":{"f":"a"}},{"span_term":{"f":"b"}}]}}"#).0,
        Span::Or(vec![t("f", "a"), t("f", "b")])
    );
    let not = |body: &str| match span(body).0 {
        Span::Not { pre, post, .. } => (pre, post),
        other => panic!("{other:?}"),
    };
    let inc_exc = r#""include":{"span_term":{"f":"a"}},"exclude":{"span_term":{"f":"b"}}"#;
    assert_eq!(not(&format!(r#"{{"span_not":{{{inc_exc}}}}}"#)), (0, 0));
    assert_eq!(
        not(&format!(r#"{{"span_not":{{{inc_exc},"dist":2}}}}"#)),
        (2, 2)
    );
    assert_eq!(
        not(&format!(r#"{{"span_not":{{{inc_exc},"pre":1,"post":3}}}}"#)),
        (1, 3)
    );
    // A negative distance is floored at 0.
    assert_eq!(
        not(&format!(r#"{{"span_not":{{{inc_exc},"pre":-1}}}}"#)),
        (0, 0)
    );
    assert_eq!(
        span(r#"{"span_first":{"match":{"span_term":{"f":"a"}},"end":3}}"#).0,
        Span::First(Box::new(t("f", "a")), 3)
    );
    let big_little = r#""big":{"span_term":{"f":"a"}},"little":{"span_term":{"f":"b"}}"#;
    assert_eq!(
        span(&format!(r#"{{"span_containing":{{{big_little}}}}}"#)).0,
        Span::Containing(Box::new(t("f", "a")), Box::new(t("f", "b")))
    );
    assert_eq!(
        span(&format!(r#"{{"span_within":{{{big_little}}}}}"#)).0,
        Span::Within(Box::new(t("f", "a")), Box::new(t("f", "b")))
    );
    for name in ["span_field_masking", "field_masking_span"] {
        let body = format!(r#"{{"{name}":{{"query":{{"span_term":{{"f":"a"}}}},"field":"g"}}}}"#);
        assert_eq!(
            span(&body).0,
            Span::Masking(Box::new(t("f", "a")), "g".into())
        );
    }
    assert_eq!(span(r#"{"span_gap":{"f":4}}"#).0, Span::Gap("f".into(), 4));
    // Java's loop reads a width inside an array.
    assert_eq!(
        span(r#"{"span_gap":{"f":[3]}}"#).0,
        Span::Gap("f".into(), 3)
    );
    // An end of 0 is allowed.
    assert_eq!(
        span(r#"{"span_first":{"match":{"span_term":{"f":"a"}},"end":0}}"#).0,
        Span::First(Box::new(t("f", "a")), 0)
    );
}

#[test]
fn each_parser_refuses_with_its_builder_s_messages() {
    let p = "parsing_exception";
    let i = "illegal_argument_exception";
    refused(
        r#"{"span_term":{"f":{"value":"a","x":1}}}"#,
        p,
        "[span_term] query does not support [x]",
    );
    refused(
        r#"{"span_term":{"f":"a","g":"b"}}"#,
        p,
        "[span_term] query doesn't support multiple fields, found [f] and [g]",
    );
    refused(
        r#"{"span_term":{"f":{"boost":2}}}"#,
        i,
        "value cannot be null",
    );
    refused(
        r#"{"span_near":{"slop":1}}"#,
        p,
        "span_near must include [clauses]",
    );
    refused(
        r#"{"span_near":{"clauses":[],"x":1}}"#,
        p,
        "[span_near] query does not support [x]",
    );
    refused(
        r#"{"span_near":{"clauses":[{"term":{"f":"a"}}]}}"#,
        p,
        "span_near [clauses] must be of type span query",
    );
    refused(
        r#"{"span_or":{"clauses":[{"span_term":{"f":{"value":"a","boost":2}}}]}}"#,
        p,
        "span_or [clauses] as a nested span clause can't have non-default boost value [2.0]",
    );
    refused(
        r#"{"span_or":{"boost":1}}"#,
        p,
        "span_or must include [clauses]",
    );
    refused(
        r#"{"span_not":{"exclude":{"span_term":{"f":"a"}}}}"#,
        p,
        "span_not must have [include] span query clause",
    );
    refused(
        r#"{"span_not":{"include":{"span_term":{"f":"a"}}}}"#,
        p,
        "span_not must have [exclude] span query clause",
    );
    refused(
        r#"{"span_not":{"include":{"span_term":{"f":"a"}},"exclude":{"span_term":{"f":"b"}},"dist":1,"pre":1}}"#,
        p,
        "span_not can either use [dist] or [pre] & [post] (or none)",
    );
    refused(
        r#"{"span_not":{"include":{"match_all":{}},"exclude":{"span_term":{"f":"b"}}}}"#,
        p,
        "span_not [include] must be of type span query",
    );
    refused(
        r#"{"span_first":{"end":1}}"#,
        p,
        "span_first must have [match] span query clause",
    );
    refused(
        r#"{"span_first":{"match":{"span_term":{"f":"a"}}}}"#,
        p,
        "span_first must have [end] set for it",
    );
    refused(
        r#"{"span_first":{"match":{"span_term":{"f":"a"}},"end":-1}}"#,
        i,
        "parameter [end] needs to be positive.",
    );
    refused(
        r#"{"span_containing":{"little":{"span_term":{"f":"a"}}}}"#,
        i,
        "inner clause [big] cannot be null.",
    );
    // `span_within` checks its clauses while parsing.
    refused(
        r#"{"span_within":{"big":{"span_term":{"f":"a"}}}}"#,
        p,
        "span_within must include [little]",
    );
    refused(
        r#"{"span_within":{"little":{"span_term":{"f":"a"}}}}"#,
        p,
        "span_within must include [big]",
    );
    refused(
        r#"{"span_within":{"big":{"span_term":{"f":"a"}},"little":{"match_all":{}}}}"#,
        p,
        "span_within [little] must be of type span query",
    );
    refused(
        r#"{"span_field_masking":{"field":"g"}}"#,
        p,
        "span_field_masking must have [query] span query clause",
    );
    refused(
        r#"{"field_masking_span":{"query":{"span_term":{"f":"a"}}}}"#,
        p,
        "span_field_masking must have [field] set for it",
    );
    refused(
        r#"{"span_field_masking":{"query":{"match_all":{}},"field":"g"}}"#,
        p,
        "[span_field_masking] query must be of type span query",
    );
    refused(
        r#"{"span_gap":{"f":1,"g":2}}"#,
        p,
        "[span_gap] query doesn't support multiple fields, found [f] and [g]",
    );
    refused(
        r#"{"span_gap":{"f":{"x":1}}}"#,
        p,
        "[span_gap] query doesn't support multiple fields, found [f] and [x]",
    );
    refused(
        r#"{"span_gap":{"":1}}"#,
        i,
        "[span_gap] field name is null or empty",
    );
    refused(
        r#"{"span_term":{"":"a"}}"#,
        i,
        "field name is null or empty",
    );
    refused(
        r#"{"span_field_masking":{"query":{"span_term":{"f":"a"}},"field":""}}"#,
        i,
        "field name is null or empty",
    );
    for q in [
        "span_or",
        "span_first",
        "span_containing",
        "span_within",
        "span_field_masking",
    ] {
        refused(
            &format!(r#"{{"{q}":{{"x":{{}}}}}}"#),
            p,
            &format!("[{q}] query does not support [x]"),
        );
    }
    // `_name` beside the field is a second field, as in Java.
    refused(
        r#"{"span_term":{"f":"a","_name":"n"}}"#,
        p,
        "[span_term] query doesn't support multiple fields, found [f] and [_name]",
    );
    // A named inner clause is not served yet.
    refused(
        r#"{"span_or":{"clauses":[{"span_term":{"f":{"value":"a","_name":"n"}}}]}}"#,
        i,
        "a [_name] on a clause inside a span query is not supported by this node yet",
    );
}
