//! `explain`: each hit carries the explanation of its score, as
//! `ExplainFetchSubPhase` and `SearchHit.toInnerXContent` give it at
//! OpenSearch 3.10.0. The engine explains a document against the query as a
//! search scored it; this module collects those explanations and writes
//! them as the hit's `_explanation` object.

use std::io::{self, Write};

use lucene_search::index_searcher::IndexSearcher;
use lucene_search::{BooleanQuery, Clause, DisjunctionMaxQuery, Explanation, TermInSetQuery};
use oss_rest::write_json_str;

use crate::search::Hit;

/// What of `query` the engine does not explain as OpenSearch does, for the
/// refusal "explain of X is not supported by this node yet".
pub fn refusal(query: &BooleanQuery) -> Option<&'static str> {
    fn clause(c: &Clause) -> Option<&'static str> {
        match c {
            Clause::Extended(e)
                if let lucene_search::extended_query::ExtendedQuery::Function(q) = &**e =>
            {
                q.value_source().queries().into_iter().find_map(clause)
            }
            Clause::Extended(_) | Clause::PointsRange(_) => Some("a range or other points query"),
            Clause::Exists(_) => Some("an exists query"),
            Clause::TermInSet(t) if t.field == "_id" => Some("an ids query"),
            Clause::Boost(b) if matches!(*b.inner, Clause::ConstantScore(_)) => {
                Some("a constant_score query with a boost")
            }
            Clause::Boost(b) => clause(&b.inner),
            Clause::ConstantScore(c) => clause(&c.inner),
            Clause::DisjunctionMax(d) => d.disjuncts.iter().find_map(clause),
            Clause::Boolean(b) => refusal(b),
            _ => None,
        }
    }
    query
        .must
        .iter()
        .chain(&query.should)
        .chain(&query.filter)
        .chain(&query.must_not)
        .find_map(clause)
}

/// `query` as Lucene's `rewrite` leaves it where that shows in an
/// explanation: a `DisjunctionMaxQuery` with a tie breaker of 1 is a
/// `BooleanQuery` of its disjuncts.
pub(crate) fn rewritten(query: &BooleanQuery) -> BooleanQuery {
    fn clause(c: &Clause) -> Clause {
        match c {
            Clause::DisjunctionMax(d) if d.tie_breaker == 1.0 => {
                // ALLOC: one box a rewritten disjunction, bounded by the query's recording.
                Clause::Boolean(Box::new(BooleanQuery {
                    should: d.disjuncts.iter().map(clause).collect(),
                    ..BooleanQuery::default()
                }))
            }
            // ALLOC: one box a dis_max, bounded by the query's recording.
            Clause::DisjunctionMax(d) => Clause::DisjunctionMax(Box::new(DisjunctionMaxQuery {
                disjuncts: d.disjuncts.iter().map(clause).collect(),
                tie_breaker: d.tie_breaker,
            })),
            // ALLOC: one box a nested bool, bounded by the query's recording.
            Clause::Boolean(b) => Clause::Boolean(Box::new(rewritten(b))),
            other => other.clone(),
        }
    }
    let mut q = query.clone();
    for list in [&mut q.must, &mut q.should, &mut q.filter, &mut q.must_not] {
        // ALLOC: one clause a clause of the query, bounded by its recording.
        *list = list.iter().map(clause).collect();
    }
    for list in [&mut q.filter, &mut q.must_not] {
        let taken = std::mem::take(list);
        // ALLOC: one clause a filter or must-not clause, bounded by the query's recording.
        *list = taken.into_iter().map(as_set_of_one).collect();
    }
    q
}

/// A keyword term query (a constant score over a term) in a filter or
/// must-not position as a one-term set. The engine's rewrite unwraps a
/// constant-scored term there, as Lucene's does, and then explains a bare
/// term with its scoring detail; OpenSearch's keyword term query is not a
/// plain term, so its explanation is the flat one a set of terms has. The
/// term is listed twice, which no `terms` query of one value produces, so
/// [`one_term`] can tell the two apart in the explanation's names.
fn as_set_of_one(c: Clause) -> Clause {
    match c {
        Clause::ConstantScore(cs) => match *cs.inner {
            // A literal: `TermInSetQuery::new` would drop the second listing.
            Clause::Term(t) => Clause::TermInSet(TermInSetQuery {
                field: t.field,
                // ALLOC: one term listed twice a keyword term, bounded by the query's recording.
                terms: vec![t.term.clone(), t.term],
            }),
            // ALLOC: one box a constant score kept, bounded by the query's recording.
            inner => Clause::ConstantScore(Box::new(lucene_search::ConstantScoreQuery::new(
                inner, cs.score,
            ))),
        },
        other => other,
    }
}

/// The explanation of document `doc` for `query`, as a hit's is given.
///
/// # Errors
/// The engine's message when the document cannot be explained.
pub fn explain_doc(
    searcher: &IndexSearcher<'_, '_>,
    query: &BooleanQuery,
    doc: i32,
) -> Result<Explanation, String> {
    searcher
        .explain(&rewritten(query), doc)
        .map(|e| as_opensearch_names_it(&e))
        // ALLOC: error path; one message.
        .map_err(|e| e.to_string())
}

/// The explanation of document `doc` for `query` already passed through
/// [`rewritten`].
///
/// # Errors
/// The engine's message when the document cannot be explained.
pub(crate) fn explain_rewritten(
    searcher: &IndexSearcher<'_, '_>,
    query: &BooleanQuery,
    doc: i32,
) -> Result<Explanation, String> {
    searcher
        .explain(query, doc)
        .map(|e| as_opensearch_names_it(&e))
        // ALLOC: error path; one message.
        .map_err(|e| e.to_string())
}

/// The explanation of each of `hits`, in order, for `query` over `segments`.
///
/// # Errors
/// The engine's message when a document cannot be explained.
pub fn explain_hits(
    searcher: &IndexSearcher<'_, '_>,
    query: &BooleanQuery,
    hits: &[Hit],
) -> Result<Vec<Explanation>, String> {
    // ALLOC: error path; one message.
    explain_hits_with_cause(searcher, query, hits).map_err(|error| error.to_string())
}

pub(crate) fn explain_hits_with_cause(
    searcher: &IndexSearcher<'_, '_>,
    query: &BooleanQuery,
    hits: &[Hit],
) -> lucene_search::Result<Vec<Explanation>> {
    let query = rewritten(query);
    hits.iter()
        .map(|h| {
            searcher
                .explain(&query, h.doc)
                .map(|e| as_opensearch_names_it(&e))
        })
        // ALLOC: one explanation a hit, at most the result window.
        .collect()
}

/// The descriptions of `e` where the engine builds a different query from
/// the one OpenSearch does: a keyword's term query is already a constant
/// score here, so a `constant_score` over it, or a filter clause that
/// Lucene's rewrite unwraps, names the term query alone.
fn as_opensearch_names_it(e: &Explanation) -> Explanation {
    let mut out = e.clone();
    // ALLOC: one explanation a detail, bounded by the query's tree.
    out.details = e.details.iter().map(as_opensearch_names_it).collect();
    if let Some(inner) = out
        .description
        .strip_prefix("ConstantScore(ConstantScore(")
        .and_then(|d| d.strip_suffix("))"))
    {
        // ALLOC: one name, the description's own length.
        out.description = format!("ConstantScore({inner})");
    }
    let required = out.description == "match on required clause, product of:";
    if let Some(clause) = out.details.get_mut(1).filter(|_| required)
        && let Some(inner) = one_term(&clause.description)
    {
        clause.description = inner;
    }
    // A filter clause that does not match: the clause and the reason it gives
    // name the unwrapped term query too.
    let failed = out
        .description
        .strip_prefix("no match on required clause (")
        .and_then(|d| d.strip_suffix(')'))
        .and_then(|d| {
            d.strip_prefix("ConstantScore(")
                .and_then(|c| c.strip_suffix(')'))
                .map(str::to_owned)
                .or_else(|| one_term(d))
        });
    if let Some(inner) = failed {
        // ALLOC: one name, the description's own length.
        out.description = format!("no match on required clause ({inner})");
        if let Some(reason) = out.details.first_mut()
            && let Some((name, id)) = reason.description.split_once(" doesn't match id ")
            && let Some(term) = name
                .strip_prefix("ConstantScore(")
                .and_then(|c| c.strip_suffix(')'))
                .map(str::to_owned)
                .or_else(|| one_term(name))
        {
            // ALLOC: one name, the description's own length.
            reason.description = format!("{term} doesn't match id {id}");
        }
    }
    out
}

/// `field:(term term)`, the name of the set [`as_set_of_one`] makes, as the
/// term query `field:term`. A set of one value, `field:(term)`, is a real
/// `terms` query and keeps its name.
fn one_term(description: &str) -> Option<String> {
    let (field, rest) = description.split_once(":(")?;
    let both = rest.strip_suffix(')')?;
    let (a, b) = both.split_once(' ')?;
    // ALLOC: one name, the description's own length.
    (a == b).then(|| format!("{field}:{a}"))
}

/// Writes `,"_explanation":{...}` for one hit: the value as Java prints the
/// number the explanation holds, its description and its details.
pub fn write_explanation(out: &mut dyn Write, e: &Explanation) -> io::Result<()> {
    out.write_all(b",\"_explanation\":")?;
    write_node(out, e)
}

/// Writes one explanation as an object: its value, description and details.
pub fn write_node(out: &mut dyn Write, e: &Explanation) -> io::Result<()> {
    write!(out, "{{\"value\":{},\"description\":", e.value_string())?;
    // OpenSearch scores through its per-field similarity, which names itself.
    write_json_str(
        out,
        &e.description
            .replace("[BM25Similarity]", "[PerFieldSimilarity]"),
    )?;
    out.write_all(b",\"details\":[")?;
    for (i, d) in e.details.iter().enumerate() {
        if i > 0 {
            out.write_all(b",")?;
        }
        write_node(out, d)?;
    }
    out.write_all(b"]}")
}

#[cfg(test)]
#[path = "explain_tests.rs"]
mod tests;
