//! docs/specs/query-percolate AC-3: the `percolate` query's body, read as
//! `PercolateQueryBuilder.PARSER` reads it. Compiled only under
//! `#[cfg(test)]`.

use super::*;
use crate::dsl::Query;
use crate::dsl::parse_chunks;

fn parsed(body: &str) -> Result<Query, Failure> {
    parse_chunks([format!(r#"{{"query":{{"percolate":{body}}}}}"#).as_bytes()])
        .map(|s| s.query.expect("a query"))
        .map_err(|e| e.into_failure())
}

fn percolate(body: &str) -> Percolate {
    match parsed(body) {
        Ok(Query::More(m)) => match *m {
            More::Percolate(q) => *q,
            other => panic!("{other:?}"),
        },
        Ok(Query::Named(n)) => match n.query {
            Query::More(m) => match *m {
                More::Percolate(q) => *q,
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    }
}

fn refusal(body: &str) -> (&'static str, String) {
    let f = parsed(body).expect_err("refused");
    (f.kind, f.reason)
}

#[test]
fn one_document_or_several_are_read_as_written() {
    let q = percolate(
        r#"{"field":"query","document":{"msg":"a b","n":[1,2.50],"o":{"x":null,"t":true}}}"#,
    );
    assert_eq!(q.field, "query");
    assert_eq!(
        q.documents,
        [r#"{"msg":"a b","n":[1,2.50],"o":{"x":null,"t":true}}"#]
    );
    assert_eq!((q.name, q.boost), (None, 1.0));
    let q = percolate(
        r#"{"documents":[{"a":"\"q\""},{"b":1}],"field":"q","name":"slot","boost":2,"_name":"n"}"#,
    );
    assert_eq!(q.documents, [r#"{"a":"\"q\""}"#, r#"{"b":1}"#]);
    assert_eq!((q.name.as_deref(), q.boost), (Some("slot"), 2.0));
}

#[test]
fn a_body_java_refuses_is_refused_with_its_message() {
    assert_eq!(
        refusal(r#"{"document":{}}"#),
        ("illegal_argument_exception", "Required [field]".into())
    );
    assert_eq!(
        refusal(r#"{"field":"q"}"#),
        (
            "illegal_argument_exception",
            "Required one of fields [document, documents, id], but none were specified. ".into()
        )
    );
    assert_eq!(
        refusal(r#"{"field":"q","document":{},"documents":[{}]}"#),
        (
            "illegal_argument_exception",
            "The following fields are not allowed together: [document, documents] ".into()
        )
    );
    let (kind, reason) = refusal(r#"{"field":"q","nope":1,"document":{}}"#);
    assert_eq!(kind, "x_content_parse_exception");
    assert!(
        reason.ends_with("[percolate] unknown field [nope]"),
        "{reason}"
    );
    let (_, reason) = refusal(r#"{"field":"q","document":[1]}"#);
    assert!(
        reason.contains("[percolate] document doesn't support values of type: START_ARRAY"),
        "{reason}"
    );
    let (_, reason) = refusal(r#"{"field":"q","documents":[1]}"#);
    assert!(
        reason.contains("[percolate] documents doesn't support values of type: VALUE_NUMBER"),
        "{reason}"
    );
    let (_, reason) = refusal(r#"{"field":{},"document":{}}"#);
    assert!(
        reason.contains("[percolate] field doesn't support values of type: START_OBJECT"),
        "{reason}"
    );
    let (_, reason) = refusal(r#"{"field":"q","index":"i","id":"1"}"#);
    assert!(
        reason.contains("percolating an indexed document"),
        "{reason}"
    );
    assert!(
        reason.contains("not supported by this node yet"),
        "{reason}"
    );
}

#[test]
fn documents_takes_one_object_as_parse_array_does() {
    let q = percolate(r#"{"field":"q","documents":{"a":1}}"#);
    assert_eq!(q.documents, [r#"{"a":1}"#]);
}

#[test]
fn the_indexed_document_keys_take_strings_and_version_a_number() {
    for (key, value, kind) in [
        ("id", "1", "VALUE_NUMBER"),
        ("id", "null", "VALUE_NULL"),
        ("index", "true", "VALUE_BOOLEAN"),
        ("routing", "2", "VALUE_NUMBER"),
        ("preference", "false", "VALUE_BOOLEAN"),
        ("version", "true", "VALUE_BOOLEAN"),
    ] {
        let (_, reason) = refusal(&format!(r#"{{"field":"q","{key}":{value}}}"#));
        assert!(
            reason.contains(&format!("{key} doesn't support values of type: {kind}")),
            "{key}: {reason}"
        );
    }
}
