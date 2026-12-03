//! The bytes a window of hits holds while a search builds them.

use lucene_search::top_field::FieldDoc;
use oss_blob::BlobStore;

use crate::OpenShard;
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
pub(crate) fn window_bytes<S: BlobStore + 'static>(
    window: usize,
    sort: &[SortKey],
    shard: &OpenShard<S>,
) -> usize {
    let terms = sort
        .iter()
        .filter(|key| match key {
            SortKey::Field { field, .. } => shard
                .meta
                .mapping
                .get(field)
                .is_some_and(|f| f.ty == FieldType::Keyword),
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
