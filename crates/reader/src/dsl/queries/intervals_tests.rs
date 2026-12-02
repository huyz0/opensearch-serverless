//! Tests of the `intervals` query's parser and builder; compiled only under
//! `#[cfg(test)]`.

// ARITH: test arithmetic on small values; an overflow panics in the test
// build, which fails it as it should.
#![allow(clippy::arithmetic_side_effects)]

use lucene_analysis::Analyzer;
use lucene_search::Clause;
use lucene_search::extended_query::ExtendedQuery;
use oss_ext::analyzer::Token;

use super::*;
use crate::dsl::Query;
use crate::dsl::parse_chunks;
use crate::lucene_query::QueryContext;
use crate::mapping::Mapping;
use crate::pinned::PinnedTokens;

fn parsed(body: &str) -> Result<More, Failure> {
    match parse_chunks([format!(r#"{{"query":{{"intervals":{body}}}}}"#).as_bytes()]) {
        Ok(s) => match s.query {
            Some(Query::More(m)) => Ok(*m),
            Some(Query::Named(n)) => match n.query {
                Query::More(m) => Ok(*m),
                other => panic!("parsed {other:?}"),
            },
            other => panic!("parsed {other:?}"),
        },
        Err(e) => Err(e.into_failure()),
    }
}

fn iv(body: &str) -> (Intervals, f32) {
    match parsed(body) {
        Ok(More::Intervals(q, boost)) => (*q, boost),
        other => panic!("{other:?}"),
    }
}

fn refused(body: &str) -> Failure {
    match parsed(body) {
        Err(f) => f,
        Ok(m) => panic!("parsed {m:?}"),
    }
}

fn matched(query: &str, max_gaps: i32, mode: IntervalMode) -> Rule {
    Rule::Match(Box::new(MatchRule {
        query: query.into(),
        max_gaps,
        mode,
        analyzer: None,
        filter: None,
        use_field: None,
    }))
}

#[test]
fn every_rule_is_read_with_opensearch_s_defaults() {
    let (q, boost) = iv(r#"{"t":{"match":{"query":"a b"},"boost":2,"_name":"n"}}"#);
    assert_eq!(q.field, "t");
    assert_eq!(q.rule, matched("a b", -1, IntervalMode::Unordered));
    assert_eq!(boost, 2.0);
    let (q, _) = iv(
        r#"{"t":{"match":{"query":"a","max_gaps":"3","mode":"Ordered",
        "analyzer":"standard","use_field":"u",
        "filter":{"NOT_CONTAINING":{"match":{"query":"x"}}}}}}"#,
    );
    let Rule::Match(m) = q.rule else { panic!() };
    assert_eq!(
        (
            m.max_gaps,
            m.mode,
            m.analyzer.as_deref(),
            m.use_field.as_deref()
        ),
        (3, IntervalMode::Ordered, Some("standard"), Some("u"))
    );
    let f = m.filter.expect("filter");
    // `IntervalFilter` lower-cases its type.
    assert_eq!(f.kind, "not_containing");
    assert_eq!(f.rule, matched("x", -1, IntervalMode::Unordered));
    // The deprecated `ordered` wins over `mode`, even a bad one.
    let (q, _) = iv(r#"{"t":{"match":{"query":"a","ordered":true,"mode":"nonsense"}}}"#);
    assert_eq!(q.rule, matched("a", -1, IntervalMode::Ordered));
    let (q, _) = iv(r#"{"t":{"match":{"query":"a","ordered":"false","mode":"ordered"}}}"#);
    assert_eq!(q.rule, matched("a", -1, IntervalMode::Unordered));
    let (q, _) = iv(r#"{"t":{"match":{"query":"a","mode":"UNORDERED_no_overlap"}}}"#);
    assert_eq!(q.rule, matched("a", -1, IntervalMode::UnorderedNoOverlap));
    // `intervals` takes one object or an array of them.
    let (q, _) = iv(r#"{"t":{"any_of":{"intervals":[{"match":{"query":"a"}},
        {"match":{"query":"b"}}]}}}"#);
    let a = matched("a", -1, IntervalMode::Unordered);
    let b = matched("b", -1, IntervalMode::Unordered);
    assert_eq!(q.rule, Rule::AnyOf(vec![a.clone(), b.clone()], None));
    let (q, _) = iv(r#"{"t":{"all_of":{"intervals":{"match":{"query":"a"}}}}}"#);
    assert_eq!(
        q.rule,
        Rule::AllOf(Box::new(AllOf {
            rules: vec![a.clone()],
            mode: IntervalMode::Unordered,
            max_gaps: -1,
            filter: None
        }))
    );
    let (q, _) = iv(
        r#"{"t":{"all_of":{"intervals":[{"match":{"query":"a"}}],"ordered":true,
        "max_gaps":0,"filter":{"before":{"match":{"query":"b"}}}}}}"#,
    );
    let Rule::AllOf(all) = q.rule else { panic!() };
    assert_eq!((all.mode, all.max_gaps), (IntervalMode::Ordered, 0));
    assert_eq!(all.filter.expect("filter").kind, "before");
}

fn assert_refused(body: &str, kind: &str, reason: &str) -> Failure {
    let f = refused(body);
    assert_eq!(f.kind, kind, "{body}: {f:?}");
    assert!(f.reason.contains(reason), "{body}: {f:?}");
    f
}

#[test]
fn the_outer_object_is_refused_with_interval_query_builder_s_messages() {
    let p = "parsing_exception";
    assert_refused(r#"{}"#, p, "Expected [FIELD_NAME] but got [END_OBJECT]");
    assert_refused(
        r#"{"t":1}"#,
        p,
        "Expected [START_OBJECT] but got [VALUE_NUMBER]",
    );
    assert_refused(
        r#"{"t":{"match":{"query":"a"},"any_of":{"intervals":[]}}}"#,
        p,
        "Only one interval rule can be specified, found [match] and [any_of]",
    );
    assert_refused(
        r#"{"t":{"boost":2}}"#,
        p,
        "Missing intervals from interval query definition",
    );
    assert_refused(
        r#"{"t":{"phrase":{}}}"#,
        p,
        "Unknown interval type [phrase], expecting one of [match, any_of, all_of, prefix, wildcard, regexp]",
    );
    assert_refused(
        r#"{"t":{"match":{"query":"a"}},"u":1}"#,
        p,
        "Expected [END_OBJECT] but got [FIELD_NAME]",
    );
    // The rules this node does not serve yet.
    for rule in ["prefix", "wildcard", "regexp", "fuzzy"] {
        let body = format!(r#"{{"t":{{"{rule}":{{"pattern":"a"}}}}}}"#);
        assert_refused(
            &body,
            "illegal_argument_exception",
            "is not supported by this node yet",
        );
    }
    assert_refused(
        r#"{"t":{"match":{"query":"a","filter":{"script":{"source":"true"}}}}}"#,
        "x_content_parse_exception",
        "[match] failed to parse field [filter]",
    );
    let f = refused(r#"{"t":{"match":{"query":"a","filter":{"script":{"source":"true"}}}}}"#);
    let cause = f.cause.expect("cause");
    assert!(
        cause
            .reason
            .contains("a [script] interval filter is not supported"),
        "{cause:?}"
    );
}

#[test]
fn a_rule_is_refused_with_its_constructing_parser_s_messages() {
    let x = "x_content_parse_exception";
    assert_refused(
        r#"{"t":{"match":"a"}}"#,
        x,
        "[match] Expected START_OBJECT but was: VALUE_STRING",
    );
    let f = assert_refused(
        r#"{"t":{"match":{"query":"a","gaps":1}}}"#,
        x,
        "[match] unknown field [gaps]",
    );
    assert!(f.reason.ends_with("]"), "{f:?}");
    assert_refused(
        r#"{"t":{"match":{"query":1}}}"#,
        x,
        "[match] query doesn't support values of type: VALUE_NUMBER",
    );
    assert_refused(
        r#"{"t":{"match":{"max_gaps":1}}}"#,
        "illegal_argument_exception",
        "Required [query]",
    );
    assert_refused(
        r#"{"t":{"any_of":{}}}"#,
        "illegal_argument_exception",
        "Required [intervals]",
    );
    assert_refused(
        r#"{"t":{"all_of":{"max_gaps":1}}}"#,
        "illegal_argument_exception",
        "Required [intervals]",
    );
    // A field parser's failure is wrapped, with the inner one as its cause.
    let f = assert_refused(
        r#"{"t":{"match":{"query":"a","max_gaps":"x"}}}"#,
        x,
        "[match] failed to parse field [max_gaps]",
    );
    assert!(f.cause.is_some(), "{f:?}");
    let f = assert_refused(
        r#"{"t":{"any_of":{"intervals":[{"match":{"query":1}}]}}}"#,
        x,
        "[any_of] failed to parse field [intervals]",
    );
    let cause = f.cause.expect("cause");
    assert!(
        cause.reason.contains("[match] query doesn't support"),
        "{cause:?}"
    );
    assert_refused(
        r#"{"t":{"all_of":{"intervals":[[]]}}}"#,
        x,
        "[all_of] failed to parse field [intervals]",
    );
    assert_refused(
        r#"{"t":{"all_of":{"intervals":[{"match":{"query":"a"},"x":1}]}}}"#,
        x,
        "[all_of] failed to parse field [intervals]",
    );
    // A bad mode fails the build once the object has ended.
    for rule in [
        r#"{"match":{"query":"a","mode":"sideways"}}"#,
        r#"{"all_of":{"intervals":[],"mode":"sideways"}}"#,
    ] {
        let body = format!(r#"{{"t":{rule}}}"#);
        let f = assert_refused(&body, x, "after last required field arrived");
        assert!(f.reason.starts_with("Failed to build ["), "{f:?}");
        let cause = f.cause.expect("cause");
        assert_eq!(cause.reason, "no mode can be parsed from ordinal sideways");
    }
}

const MAPPING: &str = r#"{"properties":{"t":{"type":"text"},"u":{"type":"text"},
    "tag":{"type":"keyword"},"p":{"type":"text","analyzer":"ext_s"},
    "off":{"type":"text","index":false}}}"#;

/// Splits on spaces; `a|b` is `a` and its synonym `b` at one position.
struct Synonyms;

impl PinnedTokens for Synonyms {
    fn tokens(&self, analyzer: &str, text: &str) -> Result<Vec<Token>, String> {
        assert_eq!(analyzer, "ext_s");
        let mut out = Vec::new();
        for word in text.split(' ').filter(|w| !w.is_empty()) {
            for (k, term) in word.split('|').enumerate() {
                out.push(Token {
                    term: term.to_owned(),
                    start: 0,
                    end: 0,
                    increment: u32::from(k == 0),
                });
            }
        }
        Ok(out)
    }
}

fn built(body: &str) -> Result<Clause, Failure> {
    let pins = vec!["ext_s".to_owned()];
    let mapping = Mapping::from_json_pinned(MAPPING, &pins).expect("mapping");
    let analyzer = Analyzer::standard(None);
    let cx = QueryContext {
        mapping: &mapping,
        analyzer: &analyzer,
        max_doc: 5,
        knn: None,
        pinned: Some(&Synonyms),
        now_millis: None,
        shard: None,
    };
    let (q, _) = iv(body);
    super::super::intervals_build::build(&cx, &q)
}

/// The built query as Lucene prints it: `field:source`.
fn tree(body: &str) -> String {
    match built(body) {
        Ok(Clause::Extended(e)) => match *e {
            ExtendedQuery::Interval(q) => format!("{}:{}", q.field, q.source),
            other => panic!("{other:?}"),
        },
        other => panic!("{body}: {other:?}"),
    }
}

fn build_failure(body: &str) -> Failure {
    match built(body) {
        Err(f) => f,
        Ok(q) => panic!("built {q:?}"),
    }
}

#[test]
fn a_match_rule_is_the_analysed_text_in_its_mode() {
    assert_eq!(tree(r#"{"t":{"match":{"query":"Alpha"}}}"#), "t:alpha");
    assert_eq!(
        tree(r#"{"t":{"match":{"query":"a b c","mode":"ordered","max_gaps":0}}}"#),
        "t:BLOCK(a,b,c)"
    );
    assert_eq!(
        tree(r#"{"t":{"match":{"query":"a b","mode":"ordered","max_gaps":2}}}"#),
        "t:MAXGAPS/2(ORDERED(a,b))"
    );
    assert_eq!(
        tree(r#"{"t":{"match":{"query":"a b"}}}"#),
        "t:UNORDERED(a,b)"
    );
    assert_eq!(
        tree(r#"{"t":{"match":{"query":"a b","mode":"unordered_no_overlap"}}}"#),
        "t:or(ORDERED(a,b),ORDERED(b,a))"
    );
    assert_eq!(
        tree(r#"{"t":{"match":{"query":"..."}}}"#),
        "t:NOMATCH(No terms in analyzed text)"
    );
    // A pinned field analyses through its pin: a synonym is a disjunction.
    assert_eq!(
        tree(r#"{"p":{"match":{"query":"a|b c","mode":"ordered"}}}"#),
        "p:ORDERED(or(a,b),c)"
    );
    // `analyzer: standard` overrides the pin.
    assert_eq!(
        tree(r#"{"p":{"match":{"query":"a|b","analyzer":"standard"}}}"#),
        "p:UNORDERED(a,b)"
    );
    // `use_field` reads that field's positions in place of the query's.
    assert_eq!(
        tree(r#"{"t":{"match":{"query":"a b","use_field":"u","mode":"ordered"}}}"#),
        "t:FIELD(u,ORDERED(a,b))"
    );
}

#[test]
fn any_of_all_of_and_filters_combine_as_java_does() {
    assert_eq!(
        tree(r#"{"t":{"any_of":{"intervals":[{"match":{"query":"a"}},{"match":{"query":"b"}}]}}}"#),
        "t:or(a,b)"
    );
    assert_eq!(
        tree(
            r#"{"t":{"all_of":{"intervals":[{"match":{"query":"a"}},{"match":{"query":"b"}}],
            "mode":"ordered","max_gaps":0}}}"#
        ),
        "t:BLOCK(a,b)"
    );
    assert_eq!(
        tree(
            r#"{"t":{"all_of":{"intervals":[{"match":{"query":"a"}},{"match":{"query":"b"}}],
            "max_gaps":3}}}"#
        ),
        "t:MAXGAPS/3(UNORDERED(a,b))"
    );
    let filters = [
        ("containing", "CONTAINING(UNORDERED(a,b),c)"),
        ("contained_by", "CONTAINED_BY(UNORDERED(a,b),c)"),
        ("not_containing", "NOT_CONTAINING(UNORDERED(a,b),c)"),
        ("not_contained_by", "NOT_CONTAINED_BY(UNORDERED(a,b),c)"),
        ("overlapping", "OVERLAPPING(UNORDERED(a,b),c)"),
        ("not_overlapping", "NON_OVERLAPPING(UNORDERED(a,b),c)"),
        // Lucene builds `before` and `after` from `containedBy` and an extended offset.
        (
            "before",
            "CONTAINED_BY(UNORDERED(a,b),EXTEND(PRECEDING(c),2147483647,0))",
        ),
        (
            "after",
            "CONTAINED_BY(UNORDERED(a,b),EXTEND(FOLLOWING(c),0,2147483647))",
        ),
    ];
    for (kind, want) in filters {
        let body = format!(
            r#"{{"t":{{"match":{{"query":"a b","filter":{{"{kind}":{{"match":{{"query":"c"}}}}}}}}}}}}"#
        );
        assert_eq!(tree(&body), format!("t:{want}"), "{kind}");
    }
    let f =
        build_failure(r#"{"t":{"match":{"query":"a","filter":{"near":{"match":{"query":"c"}}}}}}"#);
    assert_eq!(f.kind, "illegal_argument_exception");
    assert_eq!(f.reason, "Unknown filter type [near]");
}

#[test]
fn unmapped_fields_match_nothing_and_other_types_are_refused() {
    for body in [
        r#"{"missing":{"match":{"query":"a"}}}"#,
        r#"{"t":{"match":{"query":"a","use_field":"missing"}}}"#,
        r#"{"t":{"any_of":{"intervals":[{"match":{"query":"a"}},{"match":{"query":"b","use_field":"gone"}}]}}}"#,
        r#"{"t":{"all_of":{"intervals":[{"match":{"query":"b","use_field":"gone"}}]}}}"#,
        // Even a rule that would fail to build: Java checks the fields first.
        r#"{"missing":{"match":{"query":"a","filter":{"near":{"match":{"query":"c"}}}}}}"#,
    ] {
        assert!(matches!(built(body), Ok(Clause::MatchNoDocs(_))), "{body}");
    }
    let f = build_failure(r#"{"tag":{"match":{"query":"a"}}}"#);
    assert_eq!(f.kind, "illegal_argument_exception");
    assert_eq!(
        f.reason,
        "Can only use interval queries on text fields - not on [tag] which is of type [keyword]"
    );
    let f = build_failure(r#"{"t":{"match":{"query":"a","use_field":"tag"}}}"#);
    assert!(f.reason.contains("not on [tag]"), "{f:?}");
    let f = build_failure(r#"{"t":{"match":{"query":"a","analyzer":"whitespace"}}}"#);
    assert!(
        f.reason.contains("is not supported by this node yet"),
        "{f:?}"
    );
}

#[test]
fn too_many_disjunctions_for_an_ordered_phrase_are_refused() {
    // Each rule is two two-word alternatives; eleven of them is 2^11 > 1024.
    let rule = r#"{"any_of":{"intervals":[{"match":{"query":"a b","mode":"ordered","max_gaps":0}},
        {"match":{"query":"c d","mode":"ordered","max_gaps":0}}]}}"#;
    let rules = [rule; 11].join(",");
    let body =
        format!(r#"{{"t":{{"all_of":{{"intervals":[{rules}],"mode":"ordered","max_gaps":0}}}}}}"#);
    let f = build_failure(&body);
    assert_eq!(f.kind, "illegal_argument_exception");
    assert_eq!(f.reason, "Too many disjunctions to expand");
    // With gaps allowed the same rules are combined as they are.
    let body =
        format!(r#"{{"t":{{"all_of":{{"intervals":[{rules}],"mode":"ordered","max_gaps":1}}}}}}"#);
    assert!(built(&body).is_ok());
    // An unordered no-overlap fold past its bound is refused by the engine.
    let words = (0..12)
        .map(|i| format!("w{i}"))
        .collect::<Vec<_>>()
        .join(" ");
    let f = build_failure(&format!(
        r#"{{"t":{{"match":{{"query":"{words}","mode":"unordered_no_overlap"}}}}}}"#
    ));
    assert!(f.reason.contains("maxClauseCount"), "{f:?}");
}

#[test]
fn a_filter_reads_the_use_field_and_its_own_use_field_must_be_mapped() {
    // The filter is analysed for, and reads, the field `use_field` names.
    assert_eq!(
        tree(
            r#"{"t":{"match":{"query":"a","use_field":"p","filter":{"containing":{"match":{"query":"b|c"}}}}}}"#
        ),
        "t:CONTAINING(FIELD(p,a),or(b,c))"
    );
    // Java's `extractFields` does not look inside a filter, and then fails
    // on the missing field; this node refuses it as an illegal argument.
    let f = build_failure(
        r#"{"t":{"match":{"query":"a","filter":{"containing":{"match":{"query":"b","use_field":"gone"}}}}}}"#,
    );
    assert_eq!(f.reason, "no field [gone] to read intervals from");
    let f = build_failure(r#"{"off":{"match":{"query":"a"}}}"#);
    assert_eq!(
        f.reason,
        "Cannot create intervals over field [off] with no positions indexed"
    );
}

#[path = "intervals_limit_tests.rs"]
mod limits;
