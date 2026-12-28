//! What a query reads: whether it has a point clause, and the text fields it scores.

use lucene_search::extended_query::ExtendedQuery;
use lucene_search::{BooleanQuery, Clause};

/// Whether a query has a point clause, which needs the points open.
pub(crate) fn has_points(query: &BooleanQuery) -> bool {
    fn walk(c: &Clause) -> bool {
        match c {
            // A knn query's answer is fixed documents, not points.
            Clause::Extended(e) if let ExtendedQuery::Function(q) = &**e => {
                q.value_source().queries().into_iter().any(walk)
            }
            Clause::Extended(e) => !matches!(**e, ExtendedQuery::DocAndScore(_)),
            Clause::Boolean(b) => has_points(b),
            Clause::Boost(b) => walk(&b.inner),
            Clause::ConstantScore(c) => walk(&c.inner),
            Clause::DisjunctionMax(d) => d.disjuncts.iter().any(walk),
            _ => false,
        }
    }
    query
        .must
        .iter()
        .chain(&query.should)
        .chain(&query.filter)
        .chain(&query.must_not)
        .any(walk)
}

/// The DSL name of a query the highlighter does not read terms from yet,
/// when the query holds one: a `CombinedFieldQuery` or an `IntervalQuery`.
pub(crate) fn unhighlightable(query: &BooleanQuery) -> Option<&'static str> {
    let mut found = None;
    has_unhighlightable(query, &mut found);
    found
}

fn has_unhighlightable(query: &BooleanQuery, found: &mut Option<&'static str>) -> bool {
    let walk = |c: &Clause| walk_unhighlightable(c, found);
    query
        .must
        .iter()
        .chain(&query.should)
        .chain(&query.filter)
        .chain(&query.must_not)
        .any(walk)
}

fn walk_unhighlightable(c: &Clause, found: &mut Option<&'static str>) -> bool {
    let mut walk = |c: &Clause| walk_unhighlightable(c, found);
    match c {
        Clause::Extended(e) => match &**e {
            ExtendedQuery::CombinedField(_) => {
                *found = Some("a [combined_fields]");
                true
            }
            ExtendedQuery::Interval(_) => {
                *found = Some("an [intervals]");
                true
            }
            ExtendedQuery::FunctionScore(q) => walk(q.wrapped_query()),
            ExtendedQuery::ToParentBlockJoin(q) => walk(&q.child),
            _ => false,
        },
        Clause::Boolean(b) => has_unhighlightable(b, found),
        Clause::Boost(b) => walk(&b.inner),
        Clause::ConstantScore(c) => walk(&c.inner),
        Clause::DisjunctionMax(d) => d.disjuncts.iter().any(walk),
        _ => false,
    }
}

/// The text fields a query scores, whose norms it reads.
pub(crate) fn scored_fields(query: &BooleanQuery) -> Vec<String> {
    fn walk(c: &Clause, out: &mut Vec<String>) {
        match c {
            Clause::Term(lucene_search::TermQuery { field, .. })
            | Clause::Fuzzy(lucene_search::FuzzyQuery { field, .. })
            | Clause::Phrase(lucene_search::PhraseQuery { field, .. })
            | Clause::MultiPhrase(lucene_search::query::MultiPhraseQuery { field, .. })
                if !out.contains(field) =>
            {
                // ALLOC: one name a scored field, at most the query's terms.
                out.push(field.clone());
            }
            Clause::Boolean(b) => each(b, out),
            Clause::Boost(b) => walk(&b.inner, out),
            Clause::Extended(e) => {
                match &**e {
                    ExtendedQuery::FunctionScore(q) => walk(q.wrapped_query(), out),
                    ExtendedQuery::Function(q) => {
                        for feature in q.value_source().queries() {
                            walk(feature, out);
                        }
                    }
                    // Its expansion is a multi-phrase over the same field.
                    ExtendedQuery::MultiPhrasePrefix(q) if !out.contains(&q.field) => {
                        // ALLOC: one name a scored field, at most the query's terms.
                        out.push(q.field.clone());
                    }
                    // The child query's fields score the parents.
                    ExtendedQuery::ToParentBlockJoin(q) => walk(&q.child, out),
                    // Both sides of a join score with their fields' norms.
                    ExtendedQuery::LateJoin(q) => {
                        walk(&q.from_query, out);
                        walk(&q.to_query, out);
                    }
                    // A span query scores with its field's norms (a masked
                    // one's, for `span_field_masking`).
                    ExtendedQuery::Span(n) => {
                        if let Some(field) = n.field().filter(|f| !out.iter().any(|o| o == f)) {
                            // ALLOC: one name a scored field, at most the query's terms.
                            out.push(field.to_owned());
                        }
                    }
                    // Its rewritten terms score with their field's norms.
                    ExtendedQuery::CommonTerms(q) => {
                        for (field, _) in &q.terms {
                            if !out.contains(field) {
                                // ALLOC: one name a scored field, at most the query's terms.
                                out.push(field.clone());
                            }
                        }
                    }
                    // Its length is the weighted sum of every field's norm.
                    ExtendedQuery::CombinedField(q) => {
                        for (field, _) in &q.fields {
                            if !out.contains(field) {
                                // ALLOC: one name a scored field, at most the query's terms.
                                out.push(field.clone());
                            }
                        }
                    }
                    _ => {}
                }
            }
            Clause::DisjunctionMax(d) => {
                for c in &d.disjuncts {
                    walk(c, out);
                }
            }
            _ => {}
        }
    }
    fn each(q: &BooleanQuery, out: &mut Vec<String>) {
        for c in q
            .must
            .iter()
            .chain(&q.should)
            .chain(&q.filter)
            .chain(&q.must_not)
        {
            walk(c, out);
        }
    }
    // ALLOC: one entry a scored field.
    let mut out = Vec::new();
    each(query, &mut out);
    out
}
