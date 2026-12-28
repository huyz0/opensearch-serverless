//! docs/specs/query-percolate-extract AC-1: `QueryAnalyzerTests`
//! (modules/percolator, OpenSearch 3.10.0), case for case, over the clauses
//! the reader builds. Compiled only under `#[cfg(test)]`.
//!
//! Left out, each because this port treats the query as unknown or does not
//! build it:
//! - `testExtractQueryMetadata_commonTermsQuery`, `testIntervalQueries`,
//!   `testToParentBlockJoinQuery`: common terms, intervals and block joins
//!   are unknown.
//! - `testPointRangeQuery`, `testTooManyPointDimensions`,
//!   `testPointRangeQuery_lowerUpperReversed`, `testIndexOrDocValuesQuery`,
//!   `testPointRangeQuerySelectRanges`, `testRangeAndTermWithNestedMSM`,
//!   `testCombinedRangeAndTermWithMinimumShouldMatch`: points and ranges
//!   are unknown (`unknown_clauses_and_ranges` holds that instead).
//! - `testSelectBestResult`, `testselectBestResult_random`: only indexes
//!   created before 6.1 select a best result.

use lucene_search::extended_query::{BlendedTermQuery, ExtendedQuery, SynonymQuery};
use lucene_search::function::FunctionScoreQuery;
use lucene_search::query::{
    BoostQuery, ConstantScoreQuery, DisjunctionMaxQuery, MatchAllDocsQuery, MatchNoDocsQuery,
    MultiPhraseQuery, TermInSetQuery,
};
use lucene_search::spans::SpanNode;
use lucene_search::values_source::{BoxDoubleValues, DoubleValuesSource, ValuesContext};
use lucene_search::{BooleanQuery, Clause, PhraseQuery, TermQuery};
use std::collections::BTreeSet;

use super::{Analysis, analyze};

fn t(field: &str, term: &str) -> Clause {
    Clause::Term(TermQuery::new(field, term.as_bytes()))
}

fn phrase(field: &str, terms: &[&str]) -> Clause {
    Clause::Phrase(PhraseQuery::new(
        field,
        terms.iter().map(|x| x.as_bytes().to_vec()),
    ))
}

#[derive(Default)]
struct B {
    q: BooleanQuery,
}

impl B {
    fn must(mut self, c: Clause) -> Self {
        self.q.must.push(c);
        self
    }
    fn filter(mut self, c: Clause) -> Self {
        self.q.filter.push(c);
        self
    }
    fn should(mut self, c: Clause) -> Self {
        self.q.should.push(c);
        self
    }
    fn must_not(mut self, c: Clause) -> Self {
        self.q.must_not.push(c);
        self
    }
    fn msm(mut self, n: usize) -> Self {
        self.q.minimum_should_match = n;
        self
    }
    fn build(self) -> Clause {
        Clause::Boolean(Box::new(self.q))
    }
}

fn all() -> Clause {
    Clause::MatchAllDocs(MatchAllDocsQuery::new(0))
}

fn none() -> Clause {
    Clause::MatchNoDocs(MatchNoDocsQuery::default())
}

fn dis_max(qs: Vec<Clause>) -> Clause {
    Clause::DisjunctionMax(Box::new(DisjunctionMaxQuery::new(qs, 0.1)))
}

fn ext(e: ExtendedQuery) -> Clause {
    Clause::Extended(Box::new(e))
}

fn span(n: SpanNode) -> Clause {
    ext(ExtendedQuery::Span(n))
}

fn st(term: &str) -> SpanNode {
    SpanNode::Term {
        field: "_field".into(),
        term: term.as_bytes().to_vec(),
    }
}

/// OpenSearch's function score as the walk sees it: a source that boosts
/// the wrapped query.
struct OpenSearchSource(std::sync::Arc<dyn DoubleValuesSource>);

impl DoubleValuesSource for OpenSearchSource {
    fn get_values<'c>(
        &self,
        ctx: &ValuesContext<'c>,
        leaf: usize,
        scores: Option<BoxDoubleValues<'c>>,
    ) -> lucene_search::Result<BoxDoubleValues<'c>> {
        self.0.get_values(ctx, leaf, scores)
    }

    fn needs_scores(&self) -> bool {
        self.0.needs_scores()
    }

    fn is_cacheable(&self, ctx: &ValuesContext<'_>, leaf: usize) -> bool {
        self.0.is_cacheable(ctx, leaf)
    }

    fn describe(&self) -> String {
        self.0.describe()
    }

    fn boosts_wrapped_query(&self) -> bool {
        true
    }
}

fn run(q: &Clause) -> Analysis {
    analyze(q, false)
}

fn terms(of: &[(&str, &str)]) -> BTreeSet<(String, Vec<u8>)> {
    of.iter()
        .map(|(f, v)| ((*f).to_owned(), v.as_bytes().to_vec()))
        .collect()
}

/// `verified`, `minimumShouldMatch`, and the extractions.
fn check(q: &Clause, verified: bool, msm: usize, of: &[(&str, &str)]) {
    let r = run(q);
    assert!(!r.unknown, "{q:?}");
    assert_eq!((r.verified, r.msm), (verified, msm), "{q:?}");
    assert_eq!(r.terms, terms(of), "{q:?}");
}

fn check_all(q: &Clause, verified: bool) {
    let r = run(q);
    assert!(r.match_all && !r.unknown, "{q:?}");
    assert_eq!(
        (r.verified, r.msm, r.terms.len()),
        (verified, 0, 0),
        "{q:?}"
    );
}

const F1: (&str, &str) = ("_field", "_term1");
const F2: (&str, &str) = ("_field", "_term2");
const F3: (&str, &str) = ("_field", "_term3");
const F4: (&str, &str) = ("_field", "_term4");
const F5: (&str, &str) = ("_field", "_term5");

fn tq(x: (&str, &str)) -> Clause {
    t(x.0, x.1)
}

#[test]
fn term_terms_phrase_and_multi_phrase() {
    check(&t("_field", "_term"), true, 1, &[("_field", "_term")]);
    let set = Clause::TermInSet(TermInSetQuery::new(
        "_field",
        vec![b"_term1".to_vec(), b"_term2".to_vec()],
    ));
    check(&set, true, 1, &[F1, F2]);
    check(
        &phrase("_field", &["_term1", "term2"]),
        false,
        2,
        &[F1, ("_field", "term2")],
    );
    let mp = |arrays: &[&[&str]]| {
        Clause::MultiPhrase(MultiPhraseQuery::new(
            "_field",
            arrays
                .iter()
                .map(|a| a.iter().map(|x| x.as_bytes().to_vec())),
        ))
    };
    check(
        &mp(&[
            &["_term1"],
            &["_term2", "_term3"],
            &["_term4", "_term5"],
            &["_term6"],
        ]),
        false,
        4,
        &[F1, F2, F3, F4, F5, ("_field", "_term6")],
    );
    // A repeated term lowers the minimum.
    check(
        &mp(&[&["_term1"], &["_term1", "_term2"]]),
        false,
        1,
        &[F1, F2],
    );
}

#[test]
fn wrappers_synonyms_and_blended_terms() {
    let cs = Clause::ConstantScore(Box::new(ConstantScoreQuery::new(t("_field", "_term"), 1.0)));
    check(&cs, true, 1, &[("_field", "_term")]);
    let boost = Clause::Boost(Box::new(BoostQuery::new(t("_field", "_term"), 1.0)));
    check(&boost, true, 1, &[("_field", "_term")]);
    let blended = ext(ExtendedQuery::Blended(
        BlendedTermQuery::new(
            vec![
                ("_field", b"_term1".to_vec(), 1.0),
                ("_field", b"_term2".to_vec(), 1.0),
            ],
            lucene_search::extended_query::BlendedRewrite::DisjunctionMax(1.0),
        )
        .expect("blended"),
    ));
    check(&blended, true, 1, &[F1, F2]);
    let synonym = |ts: &[&str]| {
        ext(ExtendedQuery::Synonym(SynonymQuery {
            field: "_field".into(),
            terms: ts.iter().map(|x| (x.as_bytes().to_vec(), 1.0)).collect(),
        }))
    };
    let r = run(&synonym(&[]));
    assert_eq!(
        (r.verified, r.msm, r.terms.len(), r.unknown),
        (true, 0, 0, false)
    );
    check(
        &synonym(&["_value1", "_value2"]),
        true,
        1,
        &[("_field", "_value1"), ("_field", "_value2")],
    );
}

#[test]
fn span_queries() {
    check(
        &span(st("_short_term")),
        true,
        1,
        &[("_field", "_short_term")],
    );
    let two = vec![st("_short_term"), st("_very_long_term")];
    let both = [("_field", "_short_term"), ("_field", "_very_long_term")];
    let near = SpanNode::Near {
        clauses: two.clone(),
        slop: 0,
        in_order: true,
    };
    check(&span(near), false, 2, &both);
    check(&span(SpanNode::Or { clauses: two }), true, 1, &both);
    let first = SpanNode::First {
        inner: Box::new(st("_short_term")),
        end: 20,
    };
    check(&span(first), false, 1, &[("_field", "_short_term")]);
    let not = SpanNode::Not {
        include: Box::new(st("_short_term")),
        exclude: Box::new(st("_very_long_term")),
        pre: 0,
        post: 0,
    };
    check(&span(not), false, 1, &[("_field", "_short_term")]);
}

#[test]
fn match_no_docs_and_match_all() {
    let r = run(&none());
    assert_eq!(
        (r.verified, r.msm, r.terms.len(), r.match_all),
        (true, 0, 0, false)
    );
    let r = run(&B::default().must(t("field", "value")).must(none()).build());
    assert_eq!((r.verified, r.msm, r.terms.len()), (true, 0, 0));
    let value = [("field", "value")];
    check(
        &B::default()
            .should(t("field", "value"))
            .should(none())
            .build(),
        true,
        1,
        &value,
    );
    check(&dis_max(vec![t("field", "value"), none()]), true, 1, &value);

    check_all(&all(), true);
    check(
        &B::default().must(t("field", "value")).must(all()).build(),
        true,
        1,
        &value,
    );
    check_all(
        &B::default().must(all()).must(all()).must(all()).build(),
        true,
    );
    check_all(
        &B::default().must_not(all()).must(all()).must(all()).build(),
        false,
    );
    check_all(
        &B::default()
            .should(all())
            .should(all())
            .should(all())
            .build(),
        true,
    );
    check_all(
        &B::default()
            .must_not(all())
            .should(all())
            .should(all())
            .build(),
        false,
    );
    check_all(
        &B::default()
            .should(t("field", "value"))
            .should(all())
            .build(),
        true,
    );
    check(
        &B::default()
            .should(all())
            .should(t("field", "value"))
            .msm(2)
            .build(),
        true,
        1,
        &value,
    );
    check_all(
        &B::default()
            .should(all())
            .should(all())
            .should(t("field", "value"))
            .msm(2)
            .build(),
        true,
    );
}

#[test]
fn unknown_clauses_and_ranges() {
    let unknown = ext(ExtendedQuery::PointRange(
        lucene_search::extended_query::PointRangeQuery::new("n", 1, vec![0; 8], vec![9; 8])
            .expect("range"),
    ));
    assert!(run(&unknown).unknown);
    assert!(
        run(&B::default()
            .should(t("_field", "_term"))
            .should(unknown.clone())
            .build())
        .unknown
    );
    check(
        &B::default()
            .must(t("_field", "_term"))
            .must(unknown.clone())
            .build(),
        false,
        1,
        &[("_field", "_term")],
    );
    check(
        &B::default()
            .must(t("_field", "_term"))
            .must(t("_field", "_longer_term"))
            .must(unknown.clone())
            .build(),
        false,
        2,
        &[("_field", "_term"), ("_field", "_longer_term")],
    );
    assert!(run(&B::default().must(unknown.clone()).must(unknown).build()).unknown);
}

#[test]
fn dis_max_and_function_score() {
    let four = [F1, F2, F3, F4];
    check(
        &dis_max(vec![tq(F1), tq(F2), tq(F3), tq(F4)]),
        true,
        1,
        &four,
    );
    check(
        &dis_max(vec![tq(F1), tq(F2), tq(F3), phrase("_field", &["_term4"])]),
        false,
        1,
        &four,
    );
    let fs = |inner: Clause, min: Option<f32>| {
        let source = OpenSearchSource(lucene_search::values_source::constant(1.0));
        let mut q = FunctionScoreQuery::new(inner, std::sync::Arc::new(source));
        q.min_score = min;
        ext(ExtendedQuery::FunctionScore(q))
    };
    let value = [("_field", "_value")];
    check(&fs(t("_field", "_value"), None), true, 1, &value);
    check(&fs(t("_field", "_value"), Some(10.0)), false, 1, &value);
    check_all(&fs(all(), None), true);
    check_all(&fs(all(), Some(10.0)), false);
}

#[test]
fn a_build_that_can_change_and_lucene_s_visit_order() {
    // The time or an extension's analysis read while building: unknown,
    // whatever the clause.
    assert!(analyze(&t("f", "v"), true).unknown);
    // A filter clause given twice counts once, as in Lucene's set.
    check(
        &B::default().filter(tq(F1)).filter(tq(F1)).build(),
        true,
        1,
        &[F1],
    );
    // A must_not visited with a should still unverifies.
    let r = run(&B::default()
        .should(tq(F1))
        .must_not(tq(F2))
        .should(tq(F3))
        .build());
    assert_eq!((r.verified, r.msm), (false, 1));
    // A sibling with a verified parent never re-verifies what an unverified
    // one unverified. Java's `getSubVisitor` overwrites the flag, so there a
    // span near beside a filter, or a `min_score` beside a should, comes out
    // verified; the port departs conservatively.
    let near = span(SpanNode::Near {
        clauses: vec![st("_term1"), st("_term2")],
        slop: 0,
        in_order: true,
    });
    let r = run(&B::default().must(near).filter(tq(F3)).build());
    assert!(!r.unknown && !r.verified, "{r:?}");
    let cs = Clause::ConstantScore(Box::new(ConstantScoreQuery::new(tq(F3), 1.0)));
    let first = span(SpanNode::First {
        inner: Box::new(st("_term1")),
        end: 20,
    });
    let r = run(&dis_max(vec![first, cs]));
    assert!(!r.unknown && !r.verified, "{r:?}");
    let source = OpenSearchSource(lucene_search::values_source::constant(1.0));
    let min = FunctionScoreQuery::new(tq(F1), std::sync::Arc::new(source)).with_min_score(10.0);
    let r = run(&B::default()
        .must(ext(ExtendedQuery::FunctionScore(min)))
        .should(tq(F2))
        .build());
    assert!(!r.unknown && !r.verified, "{r:?}");
    // No input panics: a duplicated term in clauses that each need none.
    let r = run(&B::default().should(all()).should(all()).build());
    assert!(r.match_all);
}

#[path = "boolean_tests.rs"]
mod boolean;
