//! What a stored percolator query is narrowed by, as `QueryAnalyzer`
//! (modules/percolator, OpenSearch 3.10.0) finds it: the built query is
//! walked the way Lucene 10.4's `Query.visit` walks the matching Java
//! query, and each step is what Java's `ResultBuilder` does with it.
//!
//! A point or range clause, and every clause Java visits as a leaf, is
//! unknown. A query whose build read something that can change later (the
//! time, or a field an extension analyses) is unknown as a whole: it may
//! build differently when it is verified.

mod result;

use std::collections::BTreeSet;

use lucene_search::Clause;
use lucene_search::extended_query::ExtendedQuery;
use lucene_search::spans::SpanNode;

pub use result::{Analysis, Extraction};

/// `BooleanClause.Occur`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Occur {
    Must,
    Filter,
    Should,
    MustNot,
}

/// What `getSubVisitor` reads of its parent: whether `isVerified` holds of
/// it, and for a `BooleanQuery`, its minimum and whether it has a required
/// clause.
#[derive(Clone, Copy)]
struct Parent {
    verified: bool,
    boolean: Option<(usize, bool)>,
}

impl Parent {
    const VERIFIED: Self = Self {
        verified: true,
        boolean: None,
    };
    const UNVERIFIED: Self = Self {
        verified: false,
        boolean: None,
    };
}

/// `ResultBuilder`.
struct Builder {
    conjunction: bool,
    children: Vec<Builder>,
    verified: bool,
    msm: usize,
    terms: Vec<Analysis>,
}

impl Builder {
    fn new(conjunction: bool, msm: usize) -> Self {
        Self {
            conjunction,
            // ALLOC: one entry a sub-visitor, bounded by the stored query.
            children: Vec::new(),
            verified: true,
            msm,
            // ALLOC: one entry a leaf, bounded by the stored query.
            terms: Vec::new(),
        }
    }

    /// `getResult()`.
    fn result(self) -> Analysis {
        let mut partial = self.terms;
        partial.extend(self.children.into_iter().map(Builder::result));
        let result = match partial.len() {
            0 if self.verified => return Analysis::match_none(),
            0 => return Analysis::unknown(),
            1 => partial.pop().unwrap_or_else(Analysis::unknown),
            _ if self.conjunction => result::conjunction(partial),
            _ => result::disjunction(partial, self.msm),
        };
        if self.verified {
            result
        } else {
            result.unverify()
        }
    }

    /// `getSubVisitor(occur, parent)`: the visitor the parent's clauses of
    /// `occur` report to, or none where Java gives `EMPTY_VISITOR`. Java
    /// overwrites `verified` from the parent, so a later verified sibling
    /// re-verifies a span near or a `min_score`; here an unverified parent
    /// unverifies for good.
    fn sub(&mut self, occur: Occur, parent: Parent) -> Option<&mut Builder> {
        self.verified &= parent.verified;
        let child = match occur {
            Occur::Must | Occur::Filter => Builder::new(true, 0),
            Occur::MustNot => {
                self.verified = false;
                return None;
            }
            Occur::Should => {
                let msm = match parent.boolean {
                    Some((0, true)) => return None,
                    Some((msm, _)) => msm,
                    None => 0,
                };
                Builder::new(false, msm)
            }
        };
        self.children.push(child);
        self.children.last_mut()
    }

    /// `consumeTerms(query, terms)`, where `isVerified(query)` is
    /// `verified`.
    fn consume<'t>(&mut self, verified: bool, terms: impl Iterator<Item = (&'t str, &'t [u8])>) {
        // ALLOC: the clause's distinct terms, bounded by the stored query.
        let set: BTreeSet<Extraction> = terms.map(|(f, t)| (f.to_owned(), t.to_vec())).collect();
        if !set.is_empty() {
            let msm = if self.conjunction { set.len() } else { 1 };
            self.terms.push(Analysis::terms(verified, set, msm));
        }
    }

    /// `visitLeaf(query)` of a query Java does not narrow by.
    fn unknown(&mut self) {
        self.terms.push(Analysis::unknown());
    }
}

/// What `clause` is narrowed by. `volatile` says its build read something
/// that can change before it is verified, which makes it unknown.
#[must_use]
pub fn analyze(clause: &Clause, volatile: bool) -> Analysis {
    if volatile {
        return Analysis::unknown();
    }
    let mut top = Builder::new(false, 0);
    visit(clause, &mut top);
    top.result()
}

/// What a stored query the reader built is narrowed by: the query itself
/// when the builder's wrapper holds it alone, else the wrapper.
#[must_use]
pub fn analyze_built(built: &lucene_search::BooleanQuery, volatile: bool) -> Analysis {
    let alone = built.filter.is_empty()
        && built.should.is_empty()
        && built.must_not.is_empty()
        && built.minimum_should_match == 0;
    match built.must.as_slice() {
        [only] if alone => analyze(only, volatile),
        _ if volatile => Analysis::unknown(),
        _ => {
            let mut top = Builder::new(false, 0);
            visit_boolean(built, &mut top);
            top.result()
        }
    }
}

fn visit(clause: &Clause, v: &mut Builder) {
    match clause {
        Clause::Term(t) => v.consume(true, std::iter::once((t.field.as_str(), t.term.as_slice()))),
        Clause::TermInSet(t) => match t.terms.len() {
            0 => {}
            1 => v.consume(
                true,
                t.terms.iter().map(|x| (t.field.as_str(), x.as_slice())),
            ),
            // `consumeTermsMatching`: every term, one of them required.
            _ => {
                let set = t
                    .terms
                    .iter()
                    .map(|x| (t.field.clone(), x.clone()))
                    // ALLOC: the clause's terms, bounded by the stored query.
                    .collect();
                v.terms.push(Analysis::terms(true, set, 1));
            }
        },
        Clause::Phrase(p) => {
            if let Some(m) = v.sub(Occur::Must, Parent::UNVERIFIED) {
                m.consume(
                    false,
                    p.terms.iter().map(|t| (p.field.as_str(), t.as_slice())),
                );
            }
        }
        Clause::MultiPhrase(p) => {
            if let Some(m) = v.sub(Occur::Must, Parent::UNVERIFIED) {
                for alternatives in &p.term_arrays {
                    if let Some(s) = m.sub(Occur::Should, Parent::UNVERIFIED) {
                        s.consume(
                            false,
                            alternatives
                                .iter()
                                .map(|t| (p.field.as_str(), t.as_slice())),
                        );
                    }
                }
            }
        }
        Clause::Boolean(b) => visit_boolean(b, v),
        Clause::DisjunctionMax(d) => {
            if let Some(s) = v.sub(Occur::Should, Parent::VERIFIED) {
                d.disjuncts.iter().for_each(|q| visit(q, s));
            }
        }
        Clause::ConstantScore(c) => {
            if let Some(s) = v.sub(Occur::Filter, Parent::VERIFIED) {
                visit(&c.inner, s);
            }
        }
        Clause::Boost(b) => {
            if let Some(s) = v.sub(Occur::Must, Parent::VERIFIED) {
                visit(&b.inner, s);
            }
        }
        Clause::MatchAllDocs(_) => v.terms.push(Analysis::all(true, true)),
        Clause::MatchNoDocs(_) => v.terms.push(Analysis::match_none()),
        Clause::Extended(e) => visit_extended(e, v),
        _ => v.unknown(),
    }
}

fn visit_extended(e: &ExtendedQuery, v: &mut Builder) {
    match e {
        ExtendedQuery::Synonym(s) => {
            if let Some(sub) = v.sub(Occur::Should, Parent::VERIFIED) {
                sub.consume(
                    true,
                    s.terms
                        .iter()
                        .map(|(t, _)| (s.field.as_str(), t.as_slice())),
                );
            }
        }
        ExtendedQuery::Blended(b) => {
            if let Some(sub) = v.sub(Occur::Should, Parent::VERIFIED) {
                sub.consume(
                    true,
                    b.terms.iter().map(|(f, t, _)| (f.as_str(), t.as_slice())),
                );
            }
        }
        // OpenSearch's `FunctionScoreQuery` (the one whose source boosts the
        // wrapped query) is verified without `min_score`; Lucene's, which
        // `boosting` builds, is not.
        ExtendedQuery::FunctionScore(f) => {
            let parent = Parent {
                verified: f.min_score.is_none() && f.source().boosts_wrapped_query(),
                boolean: None,
            };
            if let Some(sub) = v.sub(Occur::Must, parent) {
                visit(f.wrapped_query(), sub);
            }
        }
        ExtendedQuery::Span(n) => visit_span(n, v),
        _ => v.unknown(),
    }
}

/// `BooleanQuery.visit`: one MUST sub-visitor for the query, its `must`
/// clauses visited into it, then a sub-visitor of it for each other occur,
/// in `Occur` order. `filter` and `must_not` are sets in Lucene, so a
/// repeated clause counts once.
fn visit_boolean(b: &lucene_search::BooleanQuery, v: &mut Builder) {
    let required = !b.must.is_empty() || !b.filter.is_empty();
    let parent = Parent {
        verified: true,
        boolean: Some((b.minimum_should_match, required)),
    };
    let Some(sub) = v.sub(Occur::Must, parent) else {
        return;
    };
    b.must.iter().for_each(|q| visit(q, sub));
    for (occur, clauses, set) in [
        (Occur::Filter, &b.filter, true),
        (Occur::Should, &b.should, false),
        (Occur::MustNot, &b.must_not, true),
    ] {
        if clauses.is_empty() {
            continue;
        }
        let Some(s) = sub.sub(occur, parent) else {
            continue;
        };
        for (i, q) in clauses.iter().enumerate() {
            if !set || !clauses.iter().take(i).any(|earlier| earlier == q) {
                visit(q, s);
            }
        }
    }
}

/// A span query's `visit`: a term is consumed, an or is a SHOULD
/// sub-visitor, the other span compounds MUST ones (and a not's exclusion a
/// MUST_NOT one); a multi-term or payload span is unknown.
fn visit_span(n: &SpanNode, v: &mut Builder) {
    match n {
        SpanNode::Term { field, term } => {
            v.consume(true, std::iter::once((field.as_str(), term.as_slice())));
        }
        SpanNode::Or { clauses } => {
            if let Some(s) = v.sub(Occur::Should, Parent::VERIFIED) {
                clauses.iter().for_each(|c| visit_span(c, s));
            }
        }
        SpanNode::Near { clauses, .. } => {
            if let Some(s) = v.sub(Occur::Must, Parent::UNVERIFIED) {
                clauses.iter().for_each(|c| visit_span(c, s));
            }
        }
        // `SpanPositionCheckQuery` and `FieldMaskingSpanQuery`.
        SpanNode::First { inner, .. }
        | SpanNode::PositionRange { inner, .. }
        | SpanNode::FieldMasking { inner, .. } => {
            if let Some(s) = v.sub(Occur::Must, Parent::UNVERIFIED) {
                visit_span(inner, s);
            }
        }
        SpanNode::Not {
            include, exclude, ..
        } => {
            if let Some(s) = v.sub(Occur::Must, Parent::UNVERIFIED) {
                visit_span(include, s);
            }
            if let Some(s) = v.sub(Occur::MustNot, Parent::UNVERIFIED) {
                visit_span(exclude, s);
            }
        }
        // `SpanContainQuery`: one MUST sub-visitor for both.
        SpanNode::Containing { big, little } | SpanNode::Within { big, little } => {
            if let Some(s) = v.sub(Occur::Must, Parent::UNVERIFIED) {
                visit_span(big, s);
                visit_span(little, s);
            }
        }
        _ => v.unknown(),
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

#[cfg(test)]
#[path = "dsl_tests.rs"]
mod dsl_tests;
