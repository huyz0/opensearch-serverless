//! What `terminate_after` is served for.

use crate::IndexInfo as _;
use std::collections::HashMap;

use crate::ShardKind;
use lucene_search::field_norms::FieldNorms;
use lucene_search::multi_segment::{OpenSegment, leaf_stats, rewrite_points_ranges};
use lucene_search::segment_match::{ScoredRanges, plain_context};
use lucene_search::terminate::terminate_after;
use lucene_search::{BooleanQuery, Clause};

use crate::SearchShard;
use crate::dsl::queries::More;
use crate::dsl::{Query, SearchSource};
use crate::failure::Failure;
use crate::mapping::{FieldType, Mapping};
use crate::search::ShardError;

mod weight_count;

/// Refuses what `terminate_after` is not served for: a collector chain this
/// node does not reproduce. A zero window needs only a count. A positive
/// window uses the engine's scored collector and its batching boundaries.
pub(crate) fn refusal(
    source: &SearchSource,
    query: &BooleanQuery,
    sorted: bool,
) -> Result<(), ShardError> {
    let not_served = |what: &str| {
        ShardError::bad_request(Failure::plain(
            "illegal_argument_exception",
            // ALLOC: error path; one message.
            format!("[terminate_after] with {what} is not supported by this node yet"),
        ))
    };
    let count_only = source.size == 0;
    if !count_only && source.min_score.is_some() {
        return Err(not_served("min_score"));
    }
    if source.track_scores {
        return Err(not_served("track_scores"));
    }
    if sorted {
        return Err(not_served("a sort"));
    }
    if !source.search_after.is_empty() {
        return Err(not_served("search_after"));
    }
    if !source.aggs.is_empty() {
        return Err(not_served("aggregations"));
    }
    if source.track_total_hits.unwrap_or(0) < source.terminate_after {
        return Err(not_served("a track_total_hits below it"));
    }
    // A query with nothing to score (a filter, a constant score, a match-all)
    // is collected by ranges, which cuts elsewhere.
    let scoring = !query.must.is_empty() || !query.should.is_empty();
    let constant = matches!(
        query.lone_clause(),
        Some(Clause::ConstantScore(_) | Clause::MatchAllDocs(_))
    );
    if !count_only && (!scoring || constant) {
        return Err(not_served("a query that does not score"));
    }
    Ok(())
}

/// One bounded window of scored documents, discarded after counting.
const SCORE_WINDOW: i32 = 256;
const SCORE_SCRATCH: usize = 8 << 10;

/// Whether the cutoff search collects a count without storing any hits.
pub(crate) fn counts_only(source: &SearchSource) -> bool {
    source.size == 0 && source.terminate_after > 0
}

/// The requested collection window, with no hit slots for a cutoff count.
pub(crate) fn collection_window(source: &SearchSource) -> usize {
    if counts_only(source) {
        0
    } else {
        source.from.saturating_add(source.size)
    }
}

/// Bytes held while counting on a shard, on top of the standard query state.
pub(crate) fn count_scratch<S: ShardKind>(source: &SearchSource, shard: &SearchShard<S>) -> usize {
    if !counts_only(source) {
        return 0;
    }
    let mapping = &shard.meta.mapping();
    let shapes = source
        .query
        .iter()
        .chain(&source.post_filter)
        .map(|query| point_work(query, mapping))
        .fold(PointWork::default(), PointWork::combined);
    let max_doc = usize::try_from(shard.reader.max_doc()).unwrap_or(usize::MAX);
    let bitsets = shapes.scorers.saturating_mul(
        max_doc
            .div_ceil(64)
            .saturating_mul(size_of::<[u64; 3]>())
            .saturating_add(16 << 10),
    );
    let sets = if shapes.sets == 0 {
        0
    } else {
        // The scorer collects matching point IDs before it builds the document
        // bitset. A multi-valued field may have more points than documents.
        // Charge the growing ID buffer including the old and new allocation.
        let points = max_points(shard).unwrap_or(usize::MAX);
        shapes
            .sets
            .saturating_mul(points)
            .saturating_mul(size_of::<[i32; 4]>())
    };
    let collector = if source.min_score.is_some() {
        SCORE_SCRATCH
    } else {
        shard
            .reader
            .segment_readers()
            .len()
            .max(4)
            .saturating_mul(size_of::<[u64; 2]>())
            .saturating_add(4 << 10)
    };
    bitsets.saturating_add(sets).saturating_add(collector)
}

fn max_points<S: ShardKind>(shard: &SearchShard<S>) -> Option<usize> {
    shard
        .reader
        .segment_readers()
        .iter()
        .try_fold(0, |maximum, segment| {
            // The reader shares this core metadata with open_points().
            let points = segment.points_reader().ok()?;
            points.field_numbers().try_fold(maximum, |count, number| {
                let field = points.field(number)?;
                Some(count.max(usize::try_from(field.point_count).ok()?))
            })
        })
}

#[derive(Default, Clone, Copy)]
struct PointWork {
    scorers: usize,
    sets: usize,
}

impl PointWork {
    fn combined(self, other: Self) -> Self {
        Self {
            scorers: self.scorers.saturating_add(other.scorers),
            sets: self.sets.saturating_add(other.sets),
        }
    }
}

fn point_field<'a>(mapping: &'a Mapping, name: &str) -> Option<&'a FieldType> {
    let field = mapping.get(mapping.alias_target(name).unwrap_or(name))?;
    match &field.ty {
        ty @ (FieldType::Int { .. }
        | FieldType::Long
        | FieldType::Date
        | FieldType::Float
        | FieldType::Double
        | FieldType::HalfFloat
        | FieldType::Scaled(_)
        | FieldType::Ip
        | FieldType::GeoPoint)
            if field.indexed =>
        {
            Some(ty)
        }
        _ => None,
    }
}

/// A flat classic query made entirely of explicit field/term pairs has
/// no clauses in the default fields. Other syntax uses the general bound.
fn explicit_point_clauses(query: &str, mapping: &Mapping) -> Option<usize> {
    query
        .split_ascii_whitespace()
        .filter(|word| !matches!(*word, "AND" | "OR" | "NOT"))
        .try_fold(0, |total: usize, word| {
            let word = word.strip_prefix(['+', '-']).unwrap_or(word);
            let (field, term) = word.split_once(':')?;
            let possible_field = !field.is_empty()
                && field
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.');
            let simple_term =
                !term.is_empty() && term.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
            (possible_field && simple_term)
                .then(|| total.saturating_add(usize::from(point_field(mapping, field).is_some())))
        })
}

/// The possible point scorers in the query. Text syntax and multi-field
/// expansion can produce clauses that do not appear individually in the DSL.
fn point_work(query: &Query, mapping: &Mapping) -> PointWork {
    let nodes = |query: &Query| point_work(query, mapping);
    let sum = |queries: &[Query]| {
        queries
            .iter()
            .map(nodes)
            .fold(PointWork::default(), PointWork::combined)
    };
    let scorers = |scorers| PointWork { scorers, sets: 0 };
    let numeric_fields = || {
        mapping
            .names()
            .filter(|name| point_field(mapping, name).is_some())
            .count()
    };
    match query {
        Query::Named(named) => nodes(&named.query),
        Query::Bool(boolean) => sum(&boolean.must)
            .combined(sum(&boolean.filter))
            .combined(sum(&boolean.should))
            .combined(sum(&boolean.must_not)),
        Query::Term { field, .. } | Query::Match { field, .. } | Query::Range { field, .. } => {
            scorers(usize::from(point_field(mapping, field).is_some()))
        }
        Query::MatchAll { .. } => PointWork::default(),
        Query::More(more) => match &**more {
            More::ConstantScore { filter, .. } => nodes(filter),
            More::DisMax { queries, .. } => sum(queries),
            More::Boosting {
                positive, negative, ..
            } => nodes(positive).combined(nodes(negative)),
            More::FunctionScore(function, _) => function
                .query
                .iter()
                .chain(
                    function
                        .functions
                        .iter()
                        .filter_map(|step| step.filter.as_ref()),
                )
                .map(nodes)
                .fold(PointWork::default(), PointWork::combined),
            More::Nested(nested, _) => nodes(&nested.query),
            More::HasJoin(join, _) => nodes(&join.query),
            More::Knn(knn) => knn.filter.as_ref().map_or_else(PointWork::default, nodes),
            More::QueryString(q, _) => {
                let actual = if q.escape {
                    None
                } else {
                    explicit_point_clauses(&q.query, mapping)
                };
                scorers(actual.unwrap_or_else(|| q.query.len().saturating_mul(numeric_fields())))
            }
            More::SimpleQueryString(q, _) => {
                scorers(q.query.len().saturating_mul(numeric_fields()))
            }
            More::MatchBoolPrefix(query, _) => {
                scorers(usize::from(point_field(mapping, &query.field).is_some()))
            }
            More::FuzzyMatch(query, _) => {
                scorers(usize::from(point_field(mapping, &query.field).is_some()))
            }
            More::MultiMatch(..) => scorers(numeric_fields()),
            More::Terms { field, values, .. } => match point_field(mapping, field) {
                Some(FieldType::Date) => scorers(values.len()),
                Some(FieldType::Ip) => PointWork {
                    scorers: values.len(),
                    sets: 1,
                },
                Some(_) => PointWork {
                    scorers: 1,
                    sets: 1,
                },
                None => PointWork::default(),
            },
            More::TermsSet(q, _) => scorers(q.values.len()),
            More::GeoBoundingBox(..)
            | More::GeoDistance(..)
            | More::GeoPolygon(..)
            | More::GeoShape(..)
            | More::DistanceFeature(..)
            | More::MatchPhrase { .. } => scorers(1),
            _ => PointWork::default(),
        },
    }
}

/// Runs the zero-window collector chain. Stock checks the cutoff when
/// entering a leaf and when collecting a match. Its unscored total collector
/// can take a leaf's whole count from Weight.count even when collection ends
/// inside that leaf.
pub(crate) fn count(
    segments: &[OpenSegment<'_>],
    norms: &[Option<&HashMap<String, FieldNorms<'_>>>],
    query: &BooleanQuery,
    min_score: Option<f32>,
    cutoff: u64,
) -> Result<(u64, bool), ShardError> {
    let rewritten = rewrite_points_ranges(query, segments);
    let query = rewritten.as_ref().unwrap_or(query);
    if let Some(min) = min_score {
        return count_with_scores(segments, norms, query, min, cutoff);
    }

    // ALLOC: a rewritten query bounded by the parsed input and a
    // count per visited leaf bounded by the shard's segment count.
    let rewritten = match query.clone().rewrite() {
        Clause::Boolean(inner) => *inner,
        clause => BooleanQuery {
            // ALLOC: one required clause returned by the rewrite.
            must: vec![clause],
            ..BooleanQuery::default()
        },
    };
    let cut = terminate_after(segments, &rewritten, cutoff).map_err(ShardError::engine)?;
    let mut total = 0u64;
    for (leaf, visited) in segments.iter().zip(cut.per_leaf) {
        let counted = weight_count::count(leaf, &rewritten)?.unwrap_or(visited);
        total = total.saturating_add(counted);
    }
    Ok((total, cut.terminated))
}

fn count_with_scores(
    segments: &[OpenSegment<'_>],
    norms: &[Option<&HashMap<String, FieldNorms<'_>>>],
    query: &BooleanQuery,
    min: f32,
    cutoff: u64,
) -> Result<(u64, bool), ShardError> {
    let global = leaf_stats(segments, query, true, None).map_err(ShardError::engine)?;
    // ALLOC: two fixed 256-entry buffers, reused across the shard's leaves.
    let mut docs = Vec::with_capacity(SCORE_WINDOW as usize);
    let mut scores = Vec::with_capacity(SCORE_WINDOW as usize);
    let mut counted = 0u64;
    for (index, leaf) in segments.iter().enumerate() {
        if counted >= cutoff {
            return Ok((cutoff, true));
        }
        let ctx = plain_context(leaf);
        let ctx = match global.as_ref() {
            Some(stats) => ctx.with_scoring(norms.get(index).copied().flatten(), stats),
            None => ctx,
        };
        let mut ranges =
            ScoredRanges::open(&ctx, query, leaf.live_docs, min, 0).map_err(ShardError::engine)?;
        let end = leaf.max_doc.unwrap_or(i32::MAX);
        while ranges
            .next(SCORE_WINDOW, end, &mut docs, &mut scores)
            .map_err(ShardError::engine)?
        {
            counted = counted.saturating_add(u64::try_from(docs.len()).unwrap_or(u64::MAX));
            if counted > cutoff {
                return Ok((cutoff, true));
            }
        }
    }
    Ok((counted, false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsl::parse_chunks;

    #[test]
    fn cutoff_query_string_with_only_text_fields_has_no_point_scratch() {
        let mapping = Mapping::from_json(
            r#"{"properties":{"title":{"type":"text"},"tag":{"type":"keyword"}}}"#,
        )
        .expect("mapping");
        let source = parse_chunks([br#"{"size":0,"terminate_after":1,"query":{"query_string":{"query":"title:brown fox"}}}"#.as_slice()]).expect("query");
        let work = point_work(source.query.as_ref().expect("query"), &mapping);
        assert_eq!((work.scorers, work.sets), (0, 0));
    }

    #[test]
    fn cutoff_numeric_full_text_queries_charge_point_scorers() {
        let mapping =
            Mapping::from_json(r#"{"properties":{"n":{"type":"long"},"title":{"type":"text"}}}"#)
                .expect("mapping");
        for query in [
            br#"{"size":0,"terminate_after":1,"query":{"match_bool_prefix":{"n":"1"}}}"#.as_slice(),
            br#"{"size":0,"terminate_after":1,"query":{"match":{"n":{"query":"1","lenient":true}}}}"#,
        ] {
            let source = parse_chunks([query]).expect("query");
            let work = point_work(source.query.as_ref().expect("clause"), &mapping);
            assert_eq!((work.scorers, work.sets), (1, 0));
        }
        let source = parse_chunks([
            br#"{"size":0,"terminate_after":1,"query":{"match_bool_prefix":{"title":"fox"}}}"#
                .as_slice(),
        ])
        .expect("query");
        let work = point_work(source.query.as_ref().expect("clause"), &mapping);
        assert_eq!((work.scorers, work.sets), (0, 0));
    }

    #[test]
    fn cutoff_explicit_text_fields_do_not_charge_numeric_fields_in_a_mixed_mapping() {
        let mapping = Mapping::from_json(
            r#"{"properties":{"title":{"type":"text"},"n":{"type":"integer"}}}"#,
        )
        .expect("mapping");
        let make = |text: &str| {
            let source = format!(
                r#"{{"size":0,"terminate_after":1,"query":{{"query_string":{{"query":"{text}"}}}}}}"#
            );
            parse_chunks([source.as_bytes()])
                .expect("query")
                .query
                .expect("clause")
        };
        let work = point_work(&make("title:brown AND title:fox"), &mapping);
        assert_eq!((work.scorers, work.sets), (0, 0));
        assert_eq!(point_work(&make("n:7 AND title:fox"), &mapping).scorers, 1);
        assert!(point_work(&make("7 AND title:fox"), &mapping).scorers > 0);
    }
}
