//! Tests of the `combined_fields` query; compiled only under `#[cfg(test)]`.

// ARITH: test arithmetic on small values; an overflow panics in the test
// build, which fails it as it should.
#![allow(clippy::arithmetic_side_effects)]

use lucene_analysis::Analyzer;
use oss_ext::analyzer::Token;

use super::*;
use crate::dsl::Query;
use crate::dsl::parse_chunks;
use crate::mapping::Mapping;
use crate::pinned::PinnedTokens;

fn parsed(body: &str) -> Result<More, Failure> {
    match parse_chunks([format!(r#"{{"query":{{"combined_fields":{body}}}}}"#).as_bytes()]) {
        Ok(s) => match s.query {
            Some(Query::More(m)) => Ok(*m),
            other => panic!("parsed {other:?}"),
        },
        Err(e) => Err(e.into_failure()),
    }
}

fn cf(body: &str) -> (CombinedFields, f32) {
    match parsed(body) {
        Ok(More::CombinedFields(q, boost)) => (*q, boost),
        other => panic!("{other:?}"),
    }
}

fn refused(body: &str) -> Failure {
    match parsed(body) {
        Err(f) => f,
        Ok(m) => panic!("parsed {m:?}"),
    }
}

#[test]
fn every_parameter_is_read_with_opensearch_s_defaults() {
    let (q, boost) = cf(r#"{"query":"a b","fields":["t^2","u"],"operator":"AND",
        "minimum_should_match":"50%","boost":3}"#);
    assert_eq!(
        q,
        CombinedFields {
            query: "a b".into(),
            fields: vec![("t".into(), 2.0), ("u".into(), 1.0)],
            operator: Operator::And,
            minimum_should_match: Some("50%".into()),
            weighted: vec![true, false],
        }
    );
    assert_eq!(boost, 3.0);
    let (q, boost) = cf(r#"{"query":"a"}"#);
    assert_eq!(
        (q.fields.len(), q.operator, q.minimum_should_match, boost),
        (0, Operator::Or, None, 1.0)
    );
    // One string is a list of one; entries are read as `text()` reads them.
    assert_eq!(
        cf(r#"{"query":"a","fields":"t^1.5"}"#).0.fields,
        [("t".into(), 1.5)]
    );
    assert_eq!(cf(r#"{"query":"a","fields":[1,true]}"#).0.fields.len(), 2);
    // A weight is read with Java's float syntax.
    assert_eq!(
        cf(r#"{"query":"a","fields":["t^2f"]}"#).0.fields,
        [("t".into(), 2.0)]
    );
    assert_eq!(
        cf(r#"{"query":"a","minimum_should_match":2}"#)
            .0
            .minimum_should_match
            .as_deref(),
        Some("2")
    );
    assert_eq!(
        cf(r#"{"query":"a","minimum_should_match":null}"#)
            .0
            .minimum_should_match,
        None
    );
    let named = parse_chunks([
        br#"{"query":{"combined_fields":{"query":"a","fields":["t"],"_name":"x"}}}"#.as_slice(),
    ])
    .map(|s| s.query);
    assert!(
        matches!(&named, Ok(Some(Query::Named(n))) if n.name == "x"),
        "{named:?}"
    );
}

#[test]
fn what_the_constructing_parser_refuses_is_refused_with_its_message() {
    let f = refused(r#"{"query":"a","feilds":["t"]}"#);
    assert_eq!(f.kind, "x_content_parse_exception");
    assert!(
        f.reason
            .contains("[combined_fields] unknown field [feilds] did you mean [fields]?"),
        "{f:?}"
    );
    for (body, name, kind) in [
        (r#"{"query":1}"#, "query", "VALUE_NUMBER"),
        (r#"{"query":null}"#, "query", "VALUE_NULL"),
        (r#"{"query":"a","fields":{}}"#, "fields", "START_OBJECT"),
        (r#"{"query":"a","operator":1}"#, "operator", "VALUE_NUMBER"),
        (
            r#"{"query":"a","minimum_should_match":[]}"#,
            "minimum_should_match",
            "START_ARRAY",
        ),
        (r#"{"query":"a","boost":true}"#, "boost", "VALUE_BOOLEAN"),
    ] {
        let f = refused(body);
        assert_eq!(f.kind, "x_content_parse_exception", "{body}");
        assert!(
            f.reason.contains(&format!(
                "[combined_fields] {name} doesn't support values of type: {kind}"
            )),
            "{body}: {f:?}"
        );
    }
    // A field parser's failure is wrapped, as `ObjectParser.parseValue` wraps it.
    for (body, name, cause) in [
        (
            r#"{"query":"a","fields":["t^x"]}"#,
            "fields",
            "For input string: \"x\"",
        ),
        (
            r#"{"query":"a","fields":[null]}"#,
            "fields",
            "Can't get text on a VALUE_NULL",
        ),
        (
            r#"{"query":"a","fields":["t^inf"]}"#,
            "fields",
            "For input string: \"inf\"",
        ),
        (
            r#"{"query":"a","fields":[["t"]]}"#,
            "fields",
            "expected value but got [START_ARRAY]",
        ),
        (
            r#"{"query":"a","operator":"xor"}"#,
            "operator",
            "No enum constant org.opensearch.index.query.Operator.XOR",
        ),
        (r#"{"query":"a","boost":"abc"}"#, "boost", "abc"),
    ] {
        let f = refused(body);
        assert_eq!(f.kind, "x_content_parse_exception", "{body}");
        assert!(
            f.reason
                .ends_with(&format!("[combined_fields] failed to parse field [{name}]")),
            "{body}: {f:?}"
        );
        let c = f
            .cause
            .as_deref()
            .unwrap_or_else(|| panic!("{body}: no cause"));
        assert!(c.reason.contains(cause), "{body}: {c:?}");
    }
    let f = refused(r#"{"fields":["t"]}"#);
    assert_eq!(f.kind, "illegal_argument_exception");
    assert!(f.reason.contains("Required [query]"), "{f:?}");
}

const MAPPING: &str = r#"{"properties":{"t":{"type":"text"},"u":{"type":"text"},
    "tag":{"type":"keyword"},"loc":{"type":"geo_point"},"year":{"type":"integer"},"fmt":{"type":"date","format":"basic_ordinal_date"},
    "p":{"type":"text","analyzer":"ext_s"},"p2":{"type":"text","analyzer":"ext_s"}}}"#;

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
        custom: None,
        now_millis: None,
        shard: None,
        volatile: None,
        unmapped: crate::unmapped::Unmapped::Lenient,
    };
    let (q, _) = cf(body);
    build(&cx, &q)
}

fn build_failure(body: &str) -> Failure {
    match built(body) {
        Err(f) => f,
        Ok(q) => panic!("built {q:?}"),
    }
}

fn combined(term: &str, fields: &[(&str, f32)]) -> Clause {
    let q = CombinedFieldQuery::new(term.as_bytes(), fields.iter().copied()).expect("weights");
    Clause::Extended(Box::new(ExtendedQuery::CombinedField(q)))
}

fn boolean(should: Vec<Clause>, must: Vec<Clause>, msm: usize) -> Clause {
    Clause::Boolean(Box::new(BooleanQuery {
        should,
        must,
        minimum_should_match: msm,
        ..BooleanQuery::default()
    }))
}

#[test]
fn each_term_is_one_combined_query_over_the_resolved_fields() {
    let tu = [("t", 2.0), ("u", 1.0)];
    assert_eq!(
        built(r#"{"query":"Quick fox","fields":["t^2","u"]}"#),
        Ok(boolean(
            vec![combined("quick", &tu), combined("fox", &tu)],
            vec![],
            0
        ))
    );
    // One term is still a boolean of one clause, which the minimum reads.
    assert_eq!(
        built(r#"{"query":"fox","fields":["t^2","u"],"minimum_should_match":"100%"}"#),
        Ok(boolean(vec![combined("fox", &tu)], vec![], 1))
    );
    assert_eq!(
        built(r#"{"query":"a b c","fields":["t"],"operator":"and"}"#),
        Ok(boolean(
            vec![],
            ["a", "b", "c"]
                .iter()
                .map(|w| combined(w, &[("t", 1.0)]))
                .collect(),
            0
        ))
    );
    assert_eq!(
        built(r#"{"query":"a b c","fields":["t","u"],"minimum_should_match":"2"}"#),
        Ok(boolean(
            ["a", "b", "c"]
                .iter()
                .map(|w| combined(w, &[("t", 1.0), ("u", 1.0)]))
                .collect(),
            vec![],
            2
        ))
    );
    // A pattern resolves over the mapping; unmapped names are dropped.
    assert_eq!(
        built(r#"{"query":"x","fields":["nope","p*"]}"#),
        Ok(boolean(
            vec![combined("x", &[("p", 1.0), ("p2", 1.0)])],
            vec![],
            0
        ))
    );
    // Nothing resolved, or no term, matches nothing.
    assert!(matches!(
        built(r#"{"query":"x"}"#),
        Ok(Clause::MatchNoDocs(_))
    ));
    assert!(matches!(
        built(r#"{"query":"x","fields":["nope"]}"#),
        Ok(Clause::MatchNoDocs(_))
    ));
    assert!(matches!(
        built(r#"{"query":" , ","fields":["t"]}"#),
        Ok(Clause::MatchNoDocs(_))
    ));
}

#[test]
fn synonyms_are_each_their_own_combined_query_under_the_operator() {
    let pq = [("p", 1.0), ("p2", 1.0)];
    // One position: `analyzeBoolean`'s synonym query is the query.
    assert_eq!(
        built(r#"{"query":"a|b","fields":["p","p2"],"minimum_should_match":"1"}"#),
        Ok(boolean(
            vec![combined("a", &pq), combined("b", &pq)],
            vec![],
            1
        ))
    );
    // Several: each position its clause, a synonym position a boolean.
    assert_eq!(
        built(r#"{"query":"a|b c","fields":["p","p2"],"operator":"and"}"#),
        Ok(boolean(
            vec![],
            vec![
                boolean(vec![], vec![combined("a", &pq), combined("b", &pq)], 0),
                combined("c", &pq),
            ],
            0
        ))
    );
}

#[test]
fn a_field_listed_twice_keeps_java_s_weight_and_patterns_skip_geo_points() {
    let t = |w: f32| Ok(boolean(vec![combined("x", &[("t", w)])], vec![], 0));
    // `parseFieldsAndWeights` multiplies only when the later entry has no `^`.
    assert_eq!(built(r#"{"query":"x","fields":["t^3","t"]}"#), t(3.0));
    assert_eq!(built(r#"{"query":"x","fields":["t","t^3"]}"#), t(3.0));
    assert_eq!(built(r#"{"query":"x","fields":["t^2","t^3"]}"#), t(3.0));
    assert_eq!(built(r#"{"query":"x","fields":["t^2","t","t"]}"#), t(2.0));
    // A pattern leaves out the `geo_point`, which no term query searches.
    let f = build_failure(r#"{"query":"x","fields":["*"]}"#);
    assert!(
        f.reason.contains("does not support [combined_fields]"),
        "{f:?}"
    );
    assert!(!f.reason.contains("[loc]"), "{f:?}");
    assert_eq!(built(r#"{"query":"x","fields":["t","l*"]}"#), t(1.0));
}

#[test]
fn fields_must_be_text_share_an_analyzer_and_weigh_at_least_one() {
    for (field, ty) in [("tag", "keyword"), ("year", "integer")] {
        let f = build_failure(&format!(r#"{{"query":"a","fields":["t","{field}"]}}"#));
        assert_eq!(f.kind, "illegal_argument_exception");
        assert_eq!(
            f.reason,
            format!("Field [{field}] of type [{ty}] does not support [combined_fields] queries")
        );
    }
    let f = build_failure(r#"{"query":"a","fields":["fmt"]}"#);
    assert!(f.reason.contains("[combined_fields] on"), "{f:?}");
    let f = build_failure(r#"{"query":"a","fields":["t","p"]}"#);
    assert_eq!(
        (f.kind, f.reason.as_str()),
        (
            "illegal_argument_exception",
            "All fields in [combined_fields] query must have the same search analyzer"
        )
    );
    let f = build_failure(r#"{"query":"a","fields":["t^0.5"]}"#);
    assert_eq!(
        (f.kind, f.reason.as_str()),
        (
            "illegal_argument_exception",
            "weight must be greater or equal to 1"
        )
    );
    // Without a term no field is weighed, as `CombinedFieldQuery.Builder` is never built.
    assert!(matches!(
        built(r#"{"query":"","fields":["t^0.5"]}"#),
        Ok(Clause::MatchNoDocs(_))
    ));
}

#[test]
fn terms_times_fields_past_the_clause_limit_are_refused() {
    let words = |n: usize| {
        (0..n)
            .map(|i| format!("w{i}"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    // Two fields: 512 terms fit, 513 do not.
    assert!(
        built(&format!(
            r#"{{"query":"{}","fields":["t","u"]}}"#,
            words(512)
        ))
        .is_ok()
    );
    let f = build_failure(&format!(
        r#"{{"query":"{}","fields":["t","u"]}}"#,
        words(513)
    ));
    assert_eq!(
        (f.kind, f.reason.as_str()),
        (
            "too_many_nested_clauses",
            "Query contains too many nested clauses; maxClauseCount is set to 1024"
        )
    );
}
