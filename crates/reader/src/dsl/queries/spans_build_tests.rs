//! Tests of the span queries' builder; compiled only under `#[cfg(test)]`.

use lucene_analysis::Analyzer;
use lucene_search::Clause;
use lucene_search::extended_query::ExtendedQuery;

use super::*;
use crate::dsl::Query;
use crate::dsl::parse_chunks;
use crate::dsl::queries::More;
use crate::mapping::Mapping;

const MAPPING: &str = r#"{"properties":{"t":{"type":"text"},"u":{"type":"text"},
    "tag":{"type":"keyword"},"n":{"type":"long"}}}"#;

fn built(query: &str) -> Result<Clause, Failure> {
    let mapping = Mapping::from_json(MAPPING).expect("mapping");
    let analyzer = Analyzer::standard(None);
    let cx = QueryContext {
        mapping: &mapping,
        analyzer: &analyzer,
        max_doc: 5,
        knn: None,
        pinned: None,
        custom: None,
        now_millis: None,
        shard: None,
        volatile: None,
        unmapped: crate::unmapped::Unmapped::Lenient,
    };
    let body = format!(r#"{{"query":{query}}}"#);
    let s = parse_chunks([body.as_bytes()]).expect("parses");
    match s.query {
        Some(Query::More(m)) => match *m {
            More::Span(s, _) => build(&cx, &s),
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    }
}

/// The built query as Lucene prints it.
fn tree(query: &str) -> String {
    match built(query) {
        Ok(Clause::Extended(e)) => match *e {
            ExtendedQuery::Span(n) => n.to_string(),
            other => panic!("{other:?}"),
        },
        other => panic!("{query}: {other:?}"),
    }
}

fn failure(query: &str, kind: &str, reason: &str) {
    match built(query) {
        Err(f) => {
            assert_eq!(f.kind, kind, "{query}: {f:?}");
            assert!(f.reason.contains(reason), "{query}: {f:?}");
        }
        Ok(q) => panic!("{query}: built {q:?}"),
    }
}

fn st(field: &str, value: &str) -> String {
    format!(r#"{{"span_term":{{"{field}":"{value}"}}}}"#)
}

#[test]
fn each_query_builds_lucene_s_span_tree() {
    assert_eq!(tree(&st("t", "a")), "t:a");
    // A keyword's term, and an unmapped field's raw value.
    assert_eq!(tree(&st("tag", "Ab")), "tag:Ab");
    assert_eq!(tree(&st("absent", "Ab")), "absent:Ab");
    let (a, b) = (st("t", "a"), st("t", "b"));
    assert_eq!(
        tree(&format!(
            r#"{{"span_near":{{"clauses":[{a},{{"span_gap":{{"t":2}}}},{b}],"slop":1}}}}"#
        )),
        "spanNear([t:a, SpanGap(t:2), t:b], 1, true)"
    );
    // One clause is that clause.
    assert_eq!(
        tree(&format!(r#"{{"span_near":{{"clauses":[{a}]}}}}"#)),
        "t:a"
    );
    assert_eq!(
        tree(&format!(r#"{{"span_or":{{"clauses":[{a},{b}]}}}}"#)),
        "spanOr([t:a, t:b])"
    );
    assert_eq!(
        tree(&format!(
            r#"{{"span_not":{{"include":{a},"exclude":{b},"pre":1,"post":2}}}}"#
        )),
        "spanNot(t:a, t:b, 1, 2)"
    );
    assert_eq!(
        tree(&format!(r#"{{"span_first":{{"match":{a},"end":2}}}}"#)),
        "spanFirst(t:a, 2)"
    );
    assert_eq!(
        tree(&format!(
            r#"{{"span_containing":{{"big":{a},"little":{b}}}}}"#
        )),
        "SpanContaining(t:a, t:b)"
    );
    assert_eq!(
        tree(&format!(r#"{{"span_within":{{"big":{a},"little":{b}}}}}"#)),
        "SpanWithin(t:a, t:b)"
    );
    let masked = st("u", "c");
    assert_eq!(
        tree(&format!(
            r#"{{"span_near":{{"clauses":[{a},{{"field_masking_span":{{"query":{masked},"field":"t"}}}}]}}}}"#
        )),
        "spanNear([t:a, mask(u:c) as t], 0, true)"
    );
}

#[test]
fn the_builder_refuses_as_lucene_does() {
    let i = "illegal_argument_exception";
    let (a, other) = (st("t", "a"), st("u", "b"));
    failure(
        &format!(r#"{{"span_near":{{"clauses":[{a},{other}]}}}}"#),
        i,
        "Cannot add clause u:b to SpanNearQuery for field t",
    );
    failure(
        &format!(r#"{{"span_near":{{"clauses":[{a},{{"span_gap":{{"u":1}}}}]}}}}"#),
        i,
        "[span_near] clauses must have same field",
    );
    failure(
        &format!(
            r#"{{"span_near":{{"clauses":[{a},{{"span_gap":{{"t":1}}}}],"in_order":false}}}}"#
        ),
        i,
        "Gaps can only be added to ordered near queries",
    );
    failure(
        &format!(r#"{{"span_or":{{"clauses":[{a},{other}]}}}}"#),
        i,
        "Clauses must have same field.",
    );
    failure(
        &format!(r#"{{"span_containing":{{"big":{a},"little":{other}}}}}"#),
        i,
        "big and little not same field",
    );
    failure(
        &format!(r#"{{"span_within":{{"big":{a},"little":{other}}}}}"#),
        i,
        "big and little not same field",
    );
    failure(
        &format!(r#"{{"span_not":{{"include":{a},"exclude":{other}}}}}"#),
        i,
        "Clauses must have same field.",
    );
    // A leading gap sets the near query's field.
    let gap_first = |in_order: bool| {
        format!(
            r#"{{"span_near":{{"clauses":[{{"span_gap":{{"t":1}}}},{other}],"in_order":{in_order}}}}}"#
        )
    };
    failure(
        &gap_first(true),
        i,
        "Cannot add clause u:b to SpanNearQuery for field t",
    );
    failure(
        &gap_first(false),
        i,
        "Gaps can only be added to ordered near queries",
    );
    // Refused as not supported, which this node reports as illegal.
    let u = i;
    failure(
        r#"{"span_gap":{"t":1}}"#,
        u,
        "a [span_gap] outside a [span_near]",
    );
    failure(
        r#"{"span_near":{"clauses":[{"span_gap":{"t":1}}]}}"#,
        u,
        "a [span_near] of one [span_gap]",
    );
    failure(&st("n", "5"), u, "a [span_term] on the non-text field [n]");
}

/// Every built term is a clause: past the limit the query is refused.
#[test]
fn a_span_tree_is_held_to_the_clause_limit() {
    let clauses = |n: usize| {
        (0..n)
            .map(|k| st("t", &format!("w{k}")))
            .collect::<Vec<_>>()
            .join(",")
    };
    let or = |n: usize| format!(r#"{{"span_or":{{"clauses":[{}]}}}}"#, clauses(n));
    assert!(built(&or(1024)).is_ok());
    failure(
        &or(1025),
        "too_many_nested_clauses",
        "maxClauseCount is set to 1024",
    );
    // A gap counts as one, as Lucene's visitor counts a leaf.
    let gapped = |n: usize| {
        format!(
            r#"{{"span_near":{{"clauses":[{},{{"span_gap":{{"t":1}}}}]}}}}"#,
            clauses(n)
        )
    };
    assert!(built(&gapped(1023)).is_ok());
    failure(
        &gapped(1024),
        "too_many_nested_clauses",
        "maxClauseCount is set to 1024",
    );
}

/// The highlighter reads a span query's terms, as Java's unified
/// highlighter does through the query's visitor.
#[test]
fn a_span_query_s_terms_are_highlighted() {
    use crate::fetch::highlight::{Highlighters, plan};
    use lucene_search::BooleanQuery;

    let q = format!(
        r#"{{"span_near":{{"clauses":[{},{}]}}}}"#,
        st("t", "fox"),
        st("t", "red")
    );
    let body = r#"{"highlight":{"fields":{"t":{}}}}"#;
    let spec = parse_chunks([body.as_bytes()])
        .expect("parses")
        .highlight
        .expect("highlight");
    let mapping = Mapping::from_json(MAPPING).expect("mapping");
    let mut query = BooleanQuery::default();
    query.must.push(built(&q).expect("builds"));
    let p = plan(&spec, (&mapping, &Default::default()), &query)
        .expect("plans")
        .expect("a field");
    let mut h = Highlighters::new(&p).expect("highlighters");
    let mut out = Vec::new();
    h.write(&mut out, br#"{"t":"a fox red here"}"#)
        .expect("writes");
    let text = String::from_utf8(out).expect("utf-8");
    assert!(text.contains("a <em>fox</em> <em>red</em> here"), "{text}");
}
