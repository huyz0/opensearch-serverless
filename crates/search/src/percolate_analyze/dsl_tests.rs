//! docs/specs/query-percolate-extract AC-2: stored queries as written,
//! parsed and built by the reader, then analysed. Each expected result is
//! what `QueryAnalyzer` gives the query OpenSearch 3.10.0's
//! `QueryBuilder.toQuery` builds for the same JSON, read from both sources.
//! A range and `nested` are unknown here, the stated difference; Java's
//! result is in the comment beside them. Compiled only under `#[cfg(test)]`.

use std::sync::atomic::{AtomicBool, Ordering};

use lucene_analysis::Analyzer;

use super::{Analysis, analyze_built};
use crate::dsl::parse_chunks;
use crate::lucene_query::{QueryContext, to_lucene};
use crate::mapping::Mapping;

const MAPPING: &str = r#"{"properties":{"t":{"type":"text"},"k":{"type":"keyword"},
    "n":{"type":"long"},"d":{"type":"date"},
    "o":{"type":"nested","properties":{"w":{"type":"keyword"}}}}}"#;

fn analysed(query: &str) -> Analysis {
    let mapping = Mapping::from_json(MAPPING).expect("mapping");
    let analyzer = Analyzer::standard(None);
    let volatile = AtomicBool::new(false);
    let cx = QueryContext {
        mapping: &mapping,
        analyzer: &analyzer,
        max_doc: 5,
        knn: None,
        pinned: None,
        custom: None,
        now_millis: Some(1_700_000_000_000),
        shard: None,
        volatile: Some(&volatile),
        unmapped: crate::unmapped::Unmapped::Lenient,
    };
    let source = parse_chunks([format!(r#"{{"query":{query}}}"#).as_bytes()]).expect("parses");
    let built = to_lucene(source.query.as_ref().expect("a query"), &cx).expect("builds");
    analyze_built(&built, volatile.load(Ordering::Relaxed))
}

fn check(query: &str, verified: bool, msm: usize, terms: &[(&str, &str)]) {
    let r = analysed(query);
    assert!(!r.unknown && !r.match_all, "{query}: {r:?}");
    assert_eq!((r.verified, r.msm), (verified, msm), "{query}: {r:?}");
    let want: std::collections::BTreeSet<_> = terms
        .iter()
        .map(|(f, v)| ((*f).to_owned(), v.as_bytes().to_vec()))
        .collect();
    assert_eq!(r.terms, want, "{query}");
}

#[test]
fn term_level_and_full_text_queries() {
    check(r#"{"term":{"k":"x"}}"#, true, 1, &[("k", "x")]);
    check(
        r#"{"terms":{"k":["x","y"]}}"#,
        true,
        1,
        &[("k", "x"), ("k", "y")],
    );
    check(r#"{"match":{"t":"Brown"}}"#, true, 1, &[("t", "brown")]);
    // `MatchQuery` builds a disjunction of the words, or a conjunction.
    check(
        r#"{"match":{"t":"quick fox"}}"#,
        true,
        1,
        &[("t", "quick"), ("t", "fox")],
    );
    check(
        r#"{"match":{"t":{"query":"quick fox","operator":"and"}}}"#,
        true,
        2,
        &[("t", "quick"), ("t", "fox")],
    );
    check(
        r#"{"match_phrase":{"t":"quick fox"}}"#,
        false,
        2,
        &[("t", "quick"), ("t", "fox")],
    );
    check(r#"{"span_term":{"t":"fox"}}"#, true, 1, &[("t", "fox")]);
    check(
        r#"{"span_or":{"clauses":[{"span_term":{"t":"a"}},{"span_term":{"t":"b"}}]}}"#,
        true,
        1,
        &[("t", "a"), ("t", "b")],
    );
}

#[test]
fn compound_queries() {
    check(
        r#"{"bool":{"must":{"term":{"k":"a"}},"filter":{"term":{"k":"b"}},"should":{"term":{"k":"c"}},"must_not":{"term":{"k":"d"}}}}"#,
        false,
        2,
        &[("k", "a"), ("k", "b")],
    );
    check(
        r#"{"bool":{"should":[{"term":{"k":"a"}},{"term":{"k":"b"}},{"term":{"k":"c"}}],"minimum_should_match":2}}"#,
        true,
        2,
        &[("k", "a"), ("k", "b"), ("k", "c")],
    );
    check(
        r#"{"dis_max":{"queries":[{"term":{"k":"a"}},{"term":{"k":"b"}}]}}"#,
        true,
        1,
        &[("k", "a"), ("k", "b")],
    );
    check(
        r#"{"constant_score":{"filter":{"term":{"k":"a"}}}}"#,
        true,
        1,
        &[("k", "a")],
    );
    check(
        r#"{"function_score":{"query":{"term":{"k":"a"}},"functions":[{"weight":2}]}}"#,
        true,
        1,
        &[("k", "a")],
    );
    check(
        r#"{"function_score":{"query":{"term":{"k":"a"}},"functions":[{"weight":2}],"min_score":1}}"#,
        false,
        1,
        &[("k", "a")],
    );
    // Java: `boosting` builds Lucene's `FunctionScoreQuery`, which is not
    // among the verified queries.
    check(
        r#"{"boosting":{"positive":{"term":{"k":"a"}},"negative":{"term":{"k":"b"}},"negative_boost":0.5}}"#,
        false,
        1,
        &[("k", "a")],
    );
    // Java: unverified (`ScriptScoreQuery`). Here `script_score` builds
    // OpenSearch's function score, verified without `min_score`: it matches
    // exactly its query, so the difference is sound.
    check(
        r#"{"script_score":{"query":{"term":{"k":"a"}},"script":{"lang":"expression","source":"1"}}}"#,
        true,
        1,
        &[("k", "a")],
    );
    let all = analysed(r#"{"match_all":{}}"#);
    assert!(
        all.match_all && all.verified && all.terms.is_empty(),
        "{all:?}"
    );
}

#[test]
fn ranges_nested_and_the_time_are_unknown() {
    // Java: a range extraction on `n`, unverified, msm 1.
    assert!(analysed(r#"{"range":{"n":{"gte":3}}}"#).unknown);
    // Java: the inner term `o.w:x`, unverified (`ToParentBlockJoinQuery`).
    assert!(analysed(r#"{"nested":{"path":"o","query":{"term":{"o.w":"x"}}}}"#).unknown);
    // Java: `k:a`, unverified, msm 1 (`DateRangeIncludingNowQuery` adds an
    // unknown to the conjunction only); here the build reads the time, so the
    // whole query is unknown, the broader result.
    let r = analysed(r#"{"bool":{"must":[{"term":{"k":"a"}},{"range":{"d":{"lte":"now"}}}]}}"#);
    assert!(r.unknown, "{r:?}");
    // A date range without the time narrows by the term beside it.
    check(
        r#"{"bool":{"must":[{"term":{"k":"a"}},{"range":{"d":{"lte":"2020-01-01"}}}]}}"#,
        false,
        1,
        &[("k", "a")],
    );
}

struct NoTokens;

impl crate::pinned::PinnedTokens for NoTokens {
    fn tokens(&self, _: &str, _: &str) -> Result<Vec<oss_ext::analyzer::Token>, String> {
        Ok(Vec::new())
    }
}

fn pinned(query: &str) -> Analysis {
    let mapping = Mapping::from_json_pinned(
        r#"{"properties":{"p":{"type":"text","analyzer":"ext_a"},"k":{"type":"keyword"}}}"#,
        &["ext_a".to_owned()],
    )
    .expect("mapping");
    let analyzer = Analyzer::standard(None);
    let volatile = AtomicBool::new(false);
    let cx = QueryContext {
        mapping: &mapping,
        analyzer: &analyzer,
        max_doc: 5,
        knn: None,
        pinned: Some(&NoTokens),
        custom: None,
        now_millis: None,
        shard: None,
        volatile: Some(&volatile),
        unmapped: crate::unmapped::Unmapped::Lenient,
    };
    let source = parse_chunks([format!(r#"{{"query":{query}}}"#).as_bytes()]).expect("parses");
    let built = to_lucene(source.query.as_ref().expect("a query"), &cx).expect("builds");
    analyze_built(&built, volatile.load(Ordering::Relaxed))
}

#[test]
fn a_field_an_extension_analyses_is_unknown() {
    // No tokens build `match_none`, which would be `complete` with no terms
    // and never a candidate once the module tokenises the document.
    assert!(pinned(r#"{"match":{"p":"error"}}"#).unknown);
    // Beside a term, which alone would narrow the conjunction.
    for q in [
        r#"{"intervals":{"p":{"match":{"query":"error"}}}}"#,
        r#"{"more_like_this":{"fields":["p"],"like":"error","min_term_freq":1,"min_doc_freq":1}}"#,
    ] {
        let both = format!(r#"{{"bool":{{"must":[{{"term":{{"k":"a"}}}},{q}]}}}}"#);
        assert!(pinned(&both).unknown, "{both}");
    }
}
