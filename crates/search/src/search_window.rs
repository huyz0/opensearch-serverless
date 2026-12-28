//! The bytes a window of hits holds while a search builds them.

use lucene_search::top_field::FieldDoc;

use crate::IndexInfo as _;
use crate::SearchShard;
use crate::ShardKind;
use crate::dsl::SortKey;
use crate::mapping::FieldType;
use crate::search::{Hit, SortValue};
use lucene_search::collector::TotalHitsRelation;

/// The longest term Lucene indexes (`IndexWriter.MAX_TERM_LENGTH`): the
/// most bytes one keyword sort value can hold.
pub const MAX_TERM_BYTES: usize = 32_766;

/// What a `terms` holds for each distinct value it counts while it
/// collects: its key, its count and its index entry.
pub const TERMS_BYTES_PER_VALUE: usize = 64;

/// The bytes `window` hits sorted by `sort` hold: see [`crate::search::hits_bytes`].
pub(crate) fn window_bytes<S: ShardKind>(
    window: usize,
    sort: &[SortKey],
    shard: &SearchShard<S>,
) -> usize {
    let terms = sort
        .iter()
        .filter(|key| match key {
            SortKey::Field { field, .. } => shard.meta.mapping().get(field).is_some_and(|f| {
                *f.read_ty(crate::mapping_served::Served::Sort) == FieldType::Keyword
            }),
            SortKey::Score { .. } | SortKey::Script { .. } | SortKey::GeoDistance(_) => false,
        })
        .count();
    let per_hit = std::mem::size_of::<Hit>()
        .saturating_add(std::mem::size_of::<FieldDoc>().saturating_mul(2))
        .saturating_add(sort.len().saturating_mul(
            std::mem::size_of::<SortValue>().saturating_add(std::mem::size_of::<[i64; 2]>()),
        ))
        .saturating_add(terms.saturating_mul(MAX_TERM_BYTES.saturating_mul(2)));
    window.saturating_mul(per_hit)
}

/// The total a search reports, as `SearchPhaseController.TopDocsStats.getTotalHits`
/// gives it for `track_total_hits` of `limit`: a count past the limit is
/// reported as that many, at least. The engine may
/// count further when it has to visit every match anyway, as for a sort.
pub fn reported(counted: u64, relation: TotalHitsRelation, limit: u64) -> (u64, bool) {
    if counted > limit {
        (limit, false)
    } else {
        (counted, relation == TotalHitsRelation::EqualTo)
    }
}

/// What one explanation of a hit for one sub-query is counted at: a term's
/// tree is about a dozen nodes with their descriptions, estimated at 4 KiB,
/// not measured.
const EXPLANATION_BYTES: usize = 4096;

/// What a hybrid search's explain keeps beyond its hits: one explanation for
/// each of the `window` hits the shard holds (which already counts a hit for
/// each sub-query and two more); nothing for another search.
pub(crate) fn explained_bytes(source: &crate::dsl::SearchSource, window: usize) -> usize {
    if source.explain && crate::hybrid::of(source).is_some() {
        window.saturating_mul(EXPLANATION_BYTES)
    } else {
        0
    }
}

/// The hits a shard holds for `source`: `window`, or for a hybrid search a
/// pagination depth of hits for each sub-query, plus the template and the one found.
pub(crate) fn held_window(source: &crate::dsl::SearchSource, docs: usize, window: usize) -> usize {
    match crate::hybrid::of(source) {
        Some(h) => h
            .pagination_depth
            .unwrap_or(source.size)
            .min(crate::search::MAX_RESULT_WINDOW)
            .min(docs)
            .saturating_mul(h.queries.len().max(1).saturating_add(2)),
        None => window,
    }
}
