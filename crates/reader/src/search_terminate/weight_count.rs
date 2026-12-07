//! Counts a leaf from query weights where Lucene can give an exact count.

use lucene_codecs::points::{IntersectVisitor, RangeMatcher, Relation};
use lucene_search::extended_query::ExtendedQuery;
use lucene_search::multi_segment::OpenSegment;
use lucene_search::weight_count::{count_field_exists_leaf, count_term_query_shortcut};
use lucene_search::{BooleanQuery, Clause, pack_i64};

use crate::search::ShardError;

/// Lucene's BooleanWeight can derive an intersection or union from a
/// single partial clause and clauses that match no documents or all of them.
pub(super) fn count(
    leaf: &OpenSegment<'_>,
    query: &BooleanQuery,
) -> Result<Option<u64>, ShardError> {
    let Some(live) = live_docs(leaf) else {
        return Ok(None);
    };
    if query.must.is_empty()
        && query.filter.is_empty()
        && query.must_not.is_empty()
        && query.minimum_should_match <= 1
    {
        return either(leaf, &query.should, live);
    }
    let required = query.must.iter().chain(&query.filter);
    let mut positive = None;
    if query.minimum_should_match == 0 && required.clone().next().is_some() {
        let mut current = live;
        for clause in required {
            match leaf_count(leaf, clause, live)? {
                Some(0) => return Ok(Some(0)),
                Some(n) if n == live => {}
                Some(n) if current == live => current = n,
                _ => return Ok(None),
            }
        }
        positive = Some(current);
    }
    let excluded = either(leaf, &query.must_not, live)?;
    Ok(match excluded {
        Some(0) => positive,
        Some(n) if n == live => Some(0),
        Some(n) if positive == Some(live) => Some(live.saturating_sub(n)),
        _ => None,
    })
}

fn either(
    leaf: &OpenSegment<'_>,
    clauses: &[Clause],
    live: u64,
) -> Result<Option<u64>, ShardError> {
    let mut partial = Some(0);
    for clause in clauses {
        match leaf_count(leaf, clause, live)? {
            Some(n) if n == live => return Ok(Some(n)),
            Some(0) => {}
            Some(n) if partial == Some(0) => partial = Some(n),
            _ => partial = None,
        }
    }
    Ok(partial)
}

fn live_docs(leaf: &OpenSegment<'_>) -> Option<u64> {
    match leaf.live_docs {
        Some(live) => u64::try_from(live.cardinality()).ok(),
        None => leaf.max_doc.and_then(|n| u64::try_from(n).ok()),
    }
}

fn leaf_count(
    leaf: &OpenSegment<'_>,
    clause: &Clause,
    live: u64,
) -> Result<Option<u64>, ShardError> {
    match clause {
        Clause::Boolean(query) => count(leaf, query),
        Clause::Boost(query) => leaf_count(leaf, &query.inner, live),
        Clause::ConstantScore(query) => leaf_count(leaf, &query.inner, live),
        Clause::MatchAllDocs(_) => Ok(Some(live)),
        Clause::MatchNoDocs(_) => Ok(Some(0)),
        Clause::Term(term) => count_term_query_shortcut(leaf.fields, leaf.live_docs, term)
            .map(|n| n.and_then(|value| u64::try_from(value).ok()))
            .map_err(ShardError::engine),
        Clause::Exists(query) => {
            let Some(reader) = leaf.reader else {
                return Ok(None);
            };
            let mut field = reader
                .field_exists_leaf(&query.field, None)
                .map_err(ShardError::engine)?;
            field.num_docs = i32::try_from(live).unwrap_or(i32::MAX);
            Ok(count_field_exists_leaf(&field).and_then(|n| u64::try_from(n).ok()))
        }
        Clause::PointsRange(query) => point_count(
            leaf,
            &query.field,
            &pack_i64(query.min),
            &pack_i64(query.max),
            1,
            8,
        ),
        Clause::Extended(query) => match &**query {
            ExtendedQuery::IndexOrDocValues(query) => leaf_count(leaf, &query.index_query, live),
            ExtendedQuery::FunctionScore(query) if query.min_score.is_none() => {
                leaf_count(leaf, &query.in_query, live)
            }
            ExtendedQuery::PointRange(query) => point_count(
                leaf,
                &query.field,
                &query.lower,
                &query.upper,
                query.num_dims,
                query.bytes_per_dim,
            ),
            _ => Ok(None),
        },
        _ => Ok(None),
    }
}

/// Lucene's PointRangeQuery weight uses the cell count with no deletions.
/// For an overlapping multi-valued or multi-dimensional field it falls
/// back to visiting matching documents.
fn point_count(
    leaf: &OpenSegment<'_>,
    field: &str,
    lower: &[u8],
    upper: &[u8],
    dims: usize,
    width: usize,
) -> Result<Option<u64>, ShardError> {
    if leaf.live_docs.is_some() {
        return Ok(None);
    }
    let Some(points) = leaf.points else {
        return Ok(Some(0));
    };
    let Some((number, field)) = points
        .field_number(field)
        .and_then(|number| points.reader.field(number).map(|field| (number, field)))
    else {
        return Ok(Some(0));
    };
    if usize::try_from(field.num_dims).ok() != Some(dims)
        || usize::try_from(field.bytes_per_dim).ok() != Some(width)
        || lower.len() != dims.saturating_mul(width)
        || lower.len() != upper.len()
    {
        return Ok(None);
    }
    // ALLOC: one point range matcher, bounded by the two packed query corners.
    let matcher = points
        .reader
        .range_matcher(number, lower, upper)
        .map_err(ShardError::engine)?;
    let relation = matcher.compare(&field.min_packed_value, &field.max_packed_value);
    if relation == Relation::CellInsideQuery {
        return Ok(u64::try_from(field.doc_count).ok());
    }
    if dims != 1 || field.point_count != i64::from(field.doc_count) {
        return Ok(None);
    }
    if relation == Relation::CellOutsideQuery {
        return Ok(Some(0));
    }
    let mut count = PointCount { matcher, count: 0 };
    let inside = points
        .reader
        .count_points(number, &mut count)
        .map_err(ShardError::engine)?;
    Ok(Some(
        count
            .count
            .saturating_add(u64::try_from(inside).unwrap_or(0)),
    ))
}

struct PointCount {
    matcher: RangeMatcher,
    count: u64,
}

impl IntersectVisitor for PointCount {
    fn compare(&mut self, min: &[u8], max: &[u8]) -> Relation {
        self.matcher.compare(min, max)
    }

    fn visit(&mut self, _: i32) {
        self.count = self.count.saturating_add(1);
    }

    fn visit_many(&mut self, docs: &[i32]) {
        self.count = self
            .count
            .saturating_add(u64::try_from(docs.len()).unwrap_or(u64::MAX));
    }

    fn visit_with_value(&mut self, _: i32, value: &[u8]) {
        if self.matcher.matches(value) {
            self.count = self.count.saturating_add(1);
        }
    }
}
