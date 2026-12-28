//! Tests of the `template` query; compiled only under `#[cfg(test)]`.

use crate::dsl::{Query, parse_chunks};
use crate::failure::Failure;

fn query(q: &str) -> Result<Option<Query>, Failure> {
    parse_chunks([format!(r#"{{"query":{q}}}"#).as_bytes()])
        .map(|s| s.query)
        .map_err(|e| e.into_failure())
}

fn same(template: &str, held: &str) {
    let got = query(template).unwrap_or_else(|e| panic!("{template}: {e:?}"));
    let want = query(held).unwrap_or_else(|e| panic!("{held}: {e:?}"));
    assert_eq!(got, want, "{template}");
    assert!(got.is_some());
}

fn refused(q: &str) -> Failure {
    match query(q) {
        Err(f) => f,
        Ok(parsed) => panic!("{q}: parsed {parsed:?}"),
    }
}

#[test]
fn a_template_is_the_query_it_holds() {
    same(
        r#"{"template":{"match":{"x0":{"query":"w3","operator":"and"}}}}"#,
        r#"{"match":{"x0":{"query":"w3","operator":"and"}}}"#,
    );
    // `${` inside a string, not at its start, is no placeholder.
    same(
        r#"{"template":{"term":{"tag":"a ${color}"}}}"#,
        r#"{"term":{"tag":"a ${color}"}}"#,
    );
    // Inside a compound query, and holding one, with a name.
    same(
        r#"{"bool":{"must":[{"template":{"bool":{"filter":[{"term":{"a":1}}],"_name":"n"}}}]}}"#,
        r#"{"bool":{"must":[{"bool":{"filter":[{"term":{"a":1}}],"_name":"n"}}]}}"#,
    );
}

#[test]
fn a_template_is_refused_with_the_rewrite_s_messages() {
    let f = refused(r#"{"template":{}}"#);
    assert_eq!(
        (f.kind, f.reason.as_str()),
        (
            "illegal_argument_exception",
            "Template string cannot be empty. A valid template must be provided."
        )
    );
    // What the held query's parse refuses is wrapped with the template
    // written back as compact JSON.
    let f = refused(r#"{"template":{"nope":{"a":[1, true,null,"x\"y",{}],"b":2.50}}}"#);
    assert_eq!(f.kind, "illegal_argument_exception");
    assert_eq!(
        f.reason,
        r#"Failed to rewrite template query: {"nope":{"a":[1,true,null,"x\"y",{}],"b":2.50}}"#
    );
    let cause = f.cause.expect("caused by");
    assert_eq!(cause.kind, "parsing_exception");
    assert!(
        cause.reason.starts_with("unknown query [nope]"),
        "{}",
        cause.reason
    );
    let f = refused(r#"{"template":{"match_all":{},"term":{"a":"b"}}}"#);
    assert_eq!(
        f.reason,
        r#"Failed to rewrite template query: {"match_all":{},"term":{"a":"b"}}"#
    );
    assert_eq!(
        f.cause.expect("caused by").reason,
        "[match_all] malformed query, expected [END_OBJECT] but found [FIELD_NAME]"
    );
    let f = refused(r#"{"template":{"nope":{"a":[{},{}],"b":[],"c\"d":[[1],[2]]}}}"#);
    assert_eq!(
        f.reason,
        r#"Failed to rewrite template query: {"nope":{"a":[{},{}],"b":[],"c\"d":[[1],[2]]}}"#
    );
    // Control characters are written back escaped, as Jackson writes them.
    let f = refused("{\"template\":{\"nope\":{\"a\":\"x\\u0001\\n\"}}}");
    assert_eq!(
        f.reason,
        r#"Failed to rewrite template query: {"nope":{"a":"x\u0001\n"}}"#
    );
    // This node's own refusals are not the rewrite's, and are not wrapped.
    let f = refused(r#"{"template":{"script":{"script":{"source":"1"}}}}"#);
    assert_eq!(
        (f.kind, f.reason.as_str()),
        (
            "illegal_argument_exception",
            "the [script] query is not supported by this node yet"
        )
    );
    assert!(f.cause.is_none());
    // A template inside a template rewrites in turn: the inner one's
    // failure is its own rewrite's, which the outer parse does not wrap.
    same(
        r#"{"template":{"template":{"term":{"a":"b"}}}}"#,
        r#"{"term":{"a":"b"}}"#,
    );
    let f = refused(r#"{"template":{"template":{"nope":{}}}}"#);
    assert_eq!(f.reason, r#"Failed to rewrite template query: {"nope":{}}"#);
    // A placeholder, as a value or a key, is refused: whether Java fills it
    // depends on the pipeline's context variables.
    for q in [
        r#"{"template":{"term":{"tag":"${color}"}}}"#,
        r#"{"template":{"bool":{"filter":[{"term":{"${field}":"x"}}]}}}"#,
    ] {
        let f = refused(q);
        assert_eq!(
            f.reason,
            "a [template] query with a \"${name}\" placeholder is not supported by this node yet",
            "{q}"
        );
    }
    // A template that is not an object is refused before any rewrite.
    let f = refused(r#"{"template":"x"}"#);
    assert_eq!(
        f.reason,
        "[template] query malformed, no start_object after query name"
    );
}
