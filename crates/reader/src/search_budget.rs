//! Heap reservation for collecting and preparing a shard search.

use oss_blob::BlobStore;

use super::{MAX_RESULT_WINDOW, TERMS_BYTES_PER_VALUE, window_bytes};
use crate::OpenShard;
use crate::aggs::bucket::{
    composite_collect, fixed_subs, keyed_subs, keyword_collect, keyword_subs, query_ranges,
};
use crate::aggs::metric::{state_bytes, top_hits, top_hits_sub};
use crate::dsl::SearchSource;
use crate::mapping::FieldType;

/// The most bytes a search of `source` on `shard` holds for its hits, which
/// the caller reserves before searching: the engine's collected hits and this
/// module's, each with its sort values, and the engine's collector queue and
/// value slots, which live beside its collected hits while they are built
/// (one more engine hit), for no more hits than the window or the shard's
/// documents. A keyword sort value counts [`MAX_TERM_BYTES`](super::MAX_TERM_BYTES) twice: the
/// engine's slot and hit, then its hit and this module's, are alive at once.
/// A full window of 10,000 hits sorted by a long was measured at 157 bytes a
/// hit beyond a one-hit search; this counts 192.
pub fn hits_bytes<S: BlobStore + 'static>(source: &SearchSource, shard: &OpenShard<S>) -> usize {
    hits_bytes_at_effort(
        source,
        shard,
        crate::knn::index_effort(&shard.meta.settings).into(),
    )
}

/// Reserves the search using the captured index effort that execution will use.
pub fn hits_bytes_at_effort<S: BlobStore + 'static>(
    source: &SearchSource,
    shard: &OpenShard<S>,
    index_effort: crate::knn::SearchEffort,
) -> usize {
    let docs = usize::try_from(shard.reader.max_doc()).unwrap_or(0);
    let window = crate::search_terminate::collection_window(source)
        .min(MAX_RESULT_WINDOW)
        .min(docs);
    let window = crate::search_window::held_window(source, docs, window);
    // Each `top_hits` collects its own window, in its own sort.
    let inner = source
        .aggs
        .iter()
        .filter_map(|agg| agg.top_hits.as_deref())
        .fold(0usize, |total, spec| {
            let window = spec
                .from
                .saturating_add(spec.size)
                .min(top_hits::MAX_INNER_RESULT_WINDOW)
                .min(docs);
            total.saturating_add(window_bytes(window, &spec.sort, shard))
        });
    let inner = inner
        .saturating_add(top_hits_sub::reserved(&source.aggs, shard, docs))
        .saturating_add(crate::search_window::explained_bytes(source, window));
    let ranges = query_ranges::QueryRanges::of(source.query.as_ref(), source.now_millis);
    // A numeric `terms` counts each distinct value its matches hold, at most one a document; a
    // keyword one counts into its field's global ordinals, whose size the segments state.
    let counted = source
        .aggs
        .iter()
        .filter_map(|agg| agg.terms.as_deref().map(|spec| (agg, spec)))
        .fold(0usize, |total, (agg, _)| {
            let keyword = shard.meta.mapping.get(&agg.field).is_some_and(|f| {
                *f.read_ty(crate::mapping_served::Served::TermsAgg) == FieldType::Keyword
            });
            total.saturating_add(if keyword {
                keyword_subs::reserved(shard, agg, keyword_collect::Parent::TOP, ranges)
            } else {
                docs.saturating_mul(TERMS_BYTES_PER_VALUE)
            })
        });
    window_bytes(window, &source.sort, shard)
        .saturating_add(crate::search_terminate::count_scratch(source, shard))
        .saturating_add(inner)
        .saturating_add(counted)
        .saturating_add(crate::aggs::bucket::significant_collect::reserved_all(
            shard,
            &source.aggs,
        ))
        .saturating_add(crate::aggs::bucket::rare_collect::reserved_all(
            shard,
            &source.aggs,
        ))
        .saturating_add(crate::aggs::metric::keyword_cardinality::reserved(
            &source.aggs,
            shard,
        ))
        .saturating_add(fixed_subs::reserved(shard, &source.aggs, ranges))
        .saturating_add(keyed_subs::reserved(shard, &source.aggs, ranges))
        .saturating_add(composite_collect::reserved_all(shard, &source.aggs))
        .saturating_add(state_bytes(&source.aggs))
        .saturating_add(crate::search_nested_bytes::bytes(source, shard))
        .saturating_add(crate::search_nested_bytes::list_bytes(source, shard))
        .saturating_add(crate::search_join::reserved(source, shard))
        .saturating_add(knn_effort_bytes_at_effort(source, shard, index_effort))
        .saturating_add(crate::knn::native_ann_bytes(source, shard))
        .saturating_add(crate::percolate::reserved(
            source.query.as_ref(),
            docs,
            source.from.saturating_add(source.size),
            source.highlight.is_some(),
        ))
        .saturating_add(crate::search_collapse_inner::reserved(source, shard))
        .saturating_add(crate::suggest_term::reserved(
            source.suggest.as_ref().map_or(&[], |s| s.terms.as_slice()),
        ))
        .saturating_add(crate::suggest_phrase::reserved(
            source
                .suggest
                .as_ref()
                .map_or(&[], |s| s.phrases.as_slice()),
        ))
}

/// The extra candidate scratch of an explicitly widened Lucene HNSW query.
/// Consumers that bound their ordinary search scratch separately reserve
/// these bytes before executing the query.
pub fn knn_effort_bytes<S: BlobStore + 'static>(
    source: &SearchSource,
    shard: &OpenShard<S>,
) -> usize {
    knn_effort_bytes_at_effort(
        source,
        shard,
        crate::knn::index_effort(&shard.meta.settings).into(),
    )
}

/// The candidate scratch for the captured index effort.
pub fn knn_effort_bytes_at_effort<S: BlobStore + 'static>(
    source: &SearchSource,
    shard: &OpenShard<S>,
    index_effort: crate::knn::SearchEffort,
) -> usize {
    if source.explain && crate::hybrid::of(source).is_some() {
        // Hybrid explanation preflight rejects vector subqueries before
        // any graph traversal can use the wider scratch space.
        return 0;
    }
    crate::knn::effort_bytes(source.query.as_ref(), shard, index_effort)
}
