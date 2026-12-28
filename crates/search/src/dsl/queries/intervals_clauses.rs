//! The clause limit of an `intervals` query: Lucene's
//! `IndexSearcher.getNumClausesCheckVisitor` counts each term an
//! `IntervalQuery` visits, and refuses a query past `maxClauseCount`.
//!
//! The count is kept while the tree is built, so that a combination whose
//! size multiplies (an `unordered_no_overlap` fold copies what it has
//! folded into both orders) is refused before it is built.

use lucene_search::intervals::IntervalsSource;

use crate::dsl::bool_query::MAX_CLAUSES;
use crate::failure::Failure;

/// `too_many_nested_clauses`, as `IndexSearcher.TooManyNestedClauses`.
pub(super) fn too_many() -> Failure {
    Failure::plain(
        "too_many_nested_clauses",
        // ALLOC: error path; one message.
        format!("Query contains too many nested clauses; maxClauseCount is set to {MAX_CLAUSES}"),
    )
}

/// Refuses `count` past the limit.
pub(super) fn check(count: usize) -> Result<usize, Failure> {
    if count > MAX_CLAUSES {
        return Err(too_many());
    }
    Ok(count)
}

/// The terms the visitor counts in `source`: each term, and each
/// multi-term pattern once, every time the tree reaches it.
pub(super) fn leaves(source: &IntervalsSource) -> usize {
    use IntervalsSource as S;
    let all = |v: &[IntervalsSource]| v.iter().fold(0usize, |n, s| n.saturating_add(leaves(s)));
    match source {
        S::Term(_) | S::PayloadFilteredTerm { .. } | S::MultiTerm { .. } => 1,
        S::NoMatch(_) => 0,
        S::Block(v)
        | S::Ordered(v)
        | S::Unordered(v)
        | S::Disjunction { sources: v, .. }
        | S::MinimumShouldMatch { sources: v, .. } => all(v),
        S::Repeating { source, .. }
        | S::Filtered { source, .. }
        | S::Extended { source, .. }
        | S::Offset { source, .. }
        | S::FixedField { source, .. } => leaves(source),
        S::Containing { big: a, small: b }
        | S::ContainedBy { small: a, big: b }
        | S::NotContaining {
            minuend: a,
            subtrahend: b,
        }
        | S::NotContainedBy {
            minuend: a,
            subtrahend: b,
        }
        | S::Overlapping {
            source: a,
            reference: b,
        }
        | S::NonOverlapping {
            minuend: a,
            subtrahend: b,
        } => leaves(a).saturating_add(leaves(b)),
    }
}

/// The terms an `unordered_no_overlap` fold of sources counting `counts`
/// holds: each step is both orders of the fold so far and the next source.
pub(super) fn no_overlap_fold(counts: &[usize]) -> usize {
    let mut it = counts.iter();
    let first = it.next().copied().unwrap_or(0);
    if counts.len() < 2 {
        return first;
    }
    it.fold(first, |fold, next| {
        fold.saturating_add(*next).saturating_mul(2)
    })
}
