//! Running a search on one open shard: the query phase.
//!
//! Ported from `QueryPhase.executeInternal` and `TopDocsCollectorContext`
//! (server/src/main/java/org/opensearch/search/query/), the result window
//! check of `DefaultSearchContext.preProcess`
//! (server/src/main/java/org/opensearch/search/DefaultSearchContext.java),
//! and `SortBuilder.buildSort`, `FieldSortBuilder.build` and
//! `ScoreSortBuilder.build`
//! (server/src/main/java/org/opensearch/search/sort/), at OpenSearch 3.10.0.
//! The top `from + size` hits are collected, counting matches exactly up to
//! `track_total_hits`' default; the first `from` are then skipped. A sort
//! that is only `_score` descending is no sort.

use std::collections::HashMap;

use lucene_analysis::Analyzer;
use lucene_search::Explanation;
use lucene_search::field_norms::FieldNorms;
use lucene_search::index_searcher::IndexSearcher;
use oss_blob::BlobStore;

use crate::OpenShard;
use crate::aggs::bucket::composite_collect;
use crate::aggs::bucket::filters_collect;
use crate::aggs::bucket::{fixed_subs, keyed_subs, keyword_collect, keyword_subs, query_ranges};
use crate::aggs::metric::{self, Partial, state_bytes};
use crate::aggs::metric::{top_hits, top_hits_sub};
use crate::dsl::SearchSource;
use crate::fetch::docvalue_fields::{self, HitField};
use crate::fetch::explain;
use crate::fetch::highlight::Plan;
use crate::fetch::hit_meta::HitMeta;
use crate::fetch::source_filter::SourceFilter;
use crate::lucene_query::{QueryContext, shard_failure, to_lucene};
use crate::mapping::FieldType;
use crate::search_options;
use crate::search_post_filter;
use crate::search_sort::sort_fields;
use crate::search_top::TopOptions;

/// `index.max_result_window`'s default: the most `from + size` may reach.
pub const MAX_RESULT_WINDOW: usize = 10_000;

/// `track_total_hits`' default: matches are counted exactly up to here.
pub const TRACK_TOTAL_HITS: u64 = crate::dsl::source::DEFAULT_TRACK_TOTAL_HITS;

pub use crate::search_sort_value::SortValue;

/// One hit: the document and what it is ranked by.
#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    /// The global document id.
    pub doc: i32,
    /// The score; `None` when sorted by fields without the score.
    pub score: Option<f32>,
    /// The sort values; empty when sorted by score. Inline for up to two
    /// keys, so a typical sorted hit costs no allocation for them.
    pub sort: SortValues,
}

/// A hit's sort values: two inline, more on the heap.
pub type SortValues = smallvec::SmallVec<[SortValue; 2]>;

/// A search's hits on one shard.
#[derive(Clone, Debug, PartialEq)]
pub struct Hits {
    /// How many documents matched, exactly when `exact`.
    pub total: u64,
    /// Whether `total` is exact rather than a lower bound.
    pub exact: bool,
    /// The best score; `None` when sorted by fields or nothing was collected.
    pub max_score: Option<f32>,
    /// The hits after `from`, at most `size`.
    pub hits: Vec<Hit>,
    /// The aggregations' shard-level results, in request order.
    pub aggregations: Vec<Partial>,
    /// Whether the response carries the total (`track_total_hits` not off).
    pub tracked: bool,
    /// What a `hybrid` query keeps for each sub-query, for the merge to fuse.
    pub parts: Option<crate::hybrid::Parts>,
    /// Whether the total is written as a bare number (`rest_total_hits_as_int`).
    pub total_as_int: bool,
    /// Whether each aggregation's key carries its type (`typed_keys`).
    pub typed_keys: bool,
    /// The sibling pipeline aggregations to compute over the aggregations.
    pub pipelines: Vec<crate::aggs::pipeline::PipelineAgg>,
    /// The `meta` of the top-level aggregations, as `(name, JSON text)`.
    pub metas: Vec<(String, String)>,
    /// What of each hit's `_source` to write.
    pub source: SourceFilter,
    /// The fields each hit's `fields` object carries, in its order.
    pub fields: Vec<HitField>,
    /// Each hit's explanation, in order; empty unless `explain` was asked.
    pub explanations: Vec<Explanation>,
    /// The named queries each hit matches, in order, with their scores; empty
    /// when the query names none.
    pub matched: Vec<Vec<(String, f32)>>,
    /// Whether `matched` is written as an object of name to score.
    pub named_scores: bool,
    /// What to highlight in each hit; `None` without `highlight`.
    pub highlight: Option<Plan>,
    /// Which of each hit's `_version`, `_seq_no` and `_primary_term` to write.
    pub meta: HitMeta,
    /// The nested inner hits of the hits, by parent document.
    pub inner: Vec<crate::search_inner_hits::ParentInner>,
    /// Whether `terminate_after` ended the shard's collection; `None` when it
    /// was not asked.
    pub terminated_early: Option<bool>,
    /// The `term` suggestions' answers, in request order.
    pub suggest: Vec<crate::suggest_term::TermSuggestion>,
}

impl Hits {
    /// Keeps the first `cap` hits and, with them, their explanations; the
    /// total and the aggregations are not touched.
    pub fn truncate(&mut self, cap: usize) {
        self.hits.truncate(cap);
        if self.explanations.len() > cap {
            self.explanations.truncate(cap);
        }
        self.matched.truncate(cap);
    }
}

pub use crate::search_error::ShardError;
pub use crate::search_window::reported;
pub(crate) use crate::search_window::window_bytes;
pub use crate::search_window::{MAX_TERM_BYTES, TERMS_BYTES_PER_VALUE};

/// The most bytes a search of `source` on `shard` holds for its hits, which
/// the caller reserves before searching: the engine's collected hits and this
/// module's, each with its sort values, and the engine's collector queue and
/// value slots, which live beside its collected hits while they are built
/// (one more engine hit), for no more hits than the window or the shard's
/// documents. A keyword sort value counts [`MAX_TERM_BYTES`] twice: the
/// engine's slot and hit, then its hit and this module's, are alive at once.
/// A full window of 10,000 hits sorted by a long was measured at 157 bytes a
/// hit beyond a one-hit search; this counts 192.
pub fn hits_bytes<S: BlobStore + 'static>(source: &SearchSource, shard: &OpenShard<S>) -> usize {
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
            let keyword = shard
                .meta
                .mapping
                .get(&agg.field)
                .is_some_and(|f| f.ty == FieldType::Keyword);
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
        .saturating_add(crate::knn::native_ann_bytes(source, shard))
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
        .saturating_add(crate::percolate::reserved(
            source.query.as_ref(),
            docs,
            source.from.saturating_add(source.size),
            source.highlight.is_some(),
        ))
        .saturating_add(crate::search_collapse_inner::reserved(source, shard))
        .saturating_add(crate::suggest_term::reserved(
            source.suggest.as_deref().unwrap_or_default(),
        ))
}

/// Runs `source` on `shard` of index `index`.
pub fn search<S: BlobStore + 'static>(
    shard: &OpenShard<S>,
    index: &str,
    source: &SearchSource,
    analyzer: &Analyzer,
) -> Result<Hits, ShardError> {
    search_with(shard, index, source, analyzer, None)
}

/// As [`search`], with `pinned` analysing the text fields an index pins an
/// analyzer for; without it a query on one is `extension_unavailable`.
pub fn search_with<S: BlobStore + 'static>(
    shard: &OpenShard<S>,
    index: &str,
    source: &SearchSource,
    analyzer: &Analyzer,
    pinned: Option<&dyn crate::pinned::PinnedTokens>,
) -> Result<Hits, ShardError> {
    let source = crate::alias_resolve::resolve_source(source, &shard.meta.mapping)
        .map_err(ShardError::bad_request)?;
    crate::suggest_term::searched(shard, &source, analyzer, |s| {
        search_shared(shard, index, s, analyzer, pinned, None)
    })
}

/// As [`search_with`], answering the `knn` nodes of the query from `shared`
/// (found once for the tree they sit in) instead of running them again.
pub(crate) fn search_shared<S: BlobStore + 'static>(
    shard: &OpenShard<S>,
    index: &str,
    source: &SearchSource,
    analyzer: &Analyzer,
    pinned: Option<&dyn crate::pinned::PinnedTokens>,
    shared: Option<&crate::knn::KnnResults>,
) -> Result<Hits, ShardError> {
    let source = &*crate::alias_resolve::resolve_source(source, &shard.meta.mapping)
        .map_err(ShardError::bad_request)?;
    if let Some(h) = crate::hybrid::of(source) {
        return crate::hybrid::search(shard, index, source, analyzer, pinned, h);
    }
    let meta = &shard.meta;
    crate::knn::models::ensure(&meta.mapping).map_err(ShardError::engine)?;
    let ltr_sets = crate::search_ltr::LtrSets::default();
    let mut shard_reference = crate::shard_ref::ShardRef::of(shard, index);
    shard_reference.ltr = crate::search_ltr::LtrScope::Shard(&ltr_sets);
    let mut cx = QueryContext {
        mapping: &meta.mapping,
        analyzer,
        max_doc: shard.reader.max_doc(),
        knn: None,
        pinned,
        now_millis: source.now_millis,
        shard: Some(shard_reference),
        volatile: None,
        unmapped: crate::unmapped::Unmapped::Lenient,
    };
    let (knn, early) = match shared {
        Some(_) => (None, None),
        None => crate::knn::prepare(shard, source.query.as_ref(), &cx, source.named_scores)
            .map_err(|f| ShardError::bad_request(shard_failure(f, index, &meta.uuid)))?
            .unzip(),
    };
    let early = early.flatten();
    cx.knn = shared.or(knn.as_ref());
    let all = crate::dsl::Query::MatchAll { boost: 1.0 };
    let query = to_lucene(source.query.as_ref().unwrap_or(&all), &cx)
        .map_err(|f| ShardError::of_query(shard_failure(f, index, &meta.uuid)))?;
    search_options::check_window(
        source.from.saturating_add(source.size),
        meta.max_result_window(),
    )?;
    let window = crate::search_terminate::collection_window(source);
    let knn_explained = source.explain && crate::knn::explain::serves(source.query.as_ref(), &cx);
    crate::search_explain::refuse(source, knn_explained, &query)?;
    let query = crate::dsl::queries::nested_build::skip_nested(query, &meta.mapping);
    let sort = sort_fields(&source.sort, shard, index, Some(&cx))?;
    crate::search_sort_nested::refuse_after(source)?;
    search_options::check(
        source,
        &query,
        sort.as_ref().map(|(_, kinds)| kinds.as_slice()),
    )?;
    docvalue_fields::check_count(&source.docvalue_fields)?;
    let after = crate::search_rescore::after_key(source, &meta.mapping, sort.as_ref())?;
    let fields = scored_fields(&query);
    let owned = shard
        .reader
        .field_norms_by_field(&fields)
        .map_err(ShardError::engine)?;
    // ALLOC: one entry a segment.
    let norms: Vec<Option<&HashMap<String, FieldNorms<'_>>>> = owned.iter().map(Some).collect();
    let mut opened = match early {
        Some(opened) => opened,
        None => shard.reader.open_segments().map_err(ShardError::engine)?,
    };
    let inner_plans = crate::search_inner_hits::plan(source.query.as_ref(), shard, index, &cx)?;
    let collapse = crate::search_collapse::plan(source, &meta.mapping)?;
    let expand =
        crate::search_collapse_inner::plan(source, shard, index, &cx, !inner_plans.is_empty())?;
    let top_plans = top_hits::plan(&source.aggs, shard, index)?;
    // The bucket limit holds before any filter is built as a query.
    for agg in &source.aggs {
        crate::aggs::bucket::check_limits(agg)?;
    }
    crate::aggs::bucket::nested_agg::check_placement(&source.aggs)?;
    let mut filter_plans = filters_collect::plan(&source.aggs, &cx)
        .map_err(|f| ShardError::of_plan(shard_failure(f, index, &meta.uuid)))?;
    let numeric_sort = sort
        .as_ref()
        .is_some_and(|(_, kinds)| crate::search_sort::reads_points(kinds))
        || top_plans.iter().any(top_hits::TopHitsPlan::numeric)
        || top_hits_sub::any_numeric_sub(&source.aggs, shard);
    let rescore = crate::search_rescore::plan(source, &cx, shard, index, sort.is_some())?;
    let ltr_log = crate::search_ltr_log::plan(source, &cx, shard, index)?;
    let rescore_points = ltr_log.has_points()
        || (rescore.as_ref()).is_some_and(crate::search_rescore::Plan::has_points)
        || crate::search_collapse_inner::reads_points(expand.as_ref(), collapse.as_ref());
    if numeric_sort
        || rescore_points
        || has_points(&query)
        || filter_plans.iter().flatten().any(has_points)
    {
        opened.open_points().map_err(ShardError::engine)?;
    }
    let segments = opened.as_open_segments();
    let query = crate::search_join::resolve(shard, &segments, &norms, query)?;
    crate::aggs::bucket::sampler::resolve(
        &source.aggs,
        &mut filter_plans,
        &segments,
        &norms,
        &query,
        cx.max_doc,
    )?;
    let match_all = to_lucene(&crate::dsl::Query::MatchAll { boost: 1.0 }, &cx)
        .map_err(|f| ShardError::of_query(shard_failure(f, index, &meta.uuid)))?;
    let aggs = crate::aggs::bucket::script_keys::fresh(&source.aggs);
    let mut aggregations = metric::collect_with_auto(
        &aggs,
        shard,
        &segments,
        (&query, &match_all),
        &filter_plans,
        &norms,
    )?;
    crate::aggs::bucket::script_keys_convert::convert(&aggs, &mut aggregations)?;
    top_hits::fill(
        &mut aggregations,
        &source.aggs,
        &top_plans,
        shard,
        &segments,
        &norms,
        &query,
    )?;
    // A total turned off counts nothing past the hits.
    let limit = source.track_total_hits.unwrap_or(0);
    let narrowed = match &source.post_filter {
        Some(filter) => Some(search_post_filter::narrowed(
            &query,
            to_lucene(filter, &cx)
                .map_err(|f| ShardError::bad_request(shard_failure(f, index, &meta.uuid)))?,
        )),
        None => None,
    };
    let mut top = crate::search_collapse::top(
        (collapse.as_ref(), rescore.as_ref()),
        (&segments, shard, &norms),
        (narrowed.as_ref().unwrap_or(&query), sort.as_ref()),
        (window, source.from, limit, after.as_ref()),
        TopOptions::of(source),
    )?;
    if let Some(r) = &rescore {
        r.apply(shard, &segments, &mut top, (source.from, window))?;
    }
    crate::search_top::populate_scores(
        &segments,
        &norms,
        &query,
        sort.as_ref(),
        &mut top,
        source.track_scores,
    )?;
    // Stock answers a size 0 search with an aggregation from the shard's document
    // count and says it ended early (a pipeline aggregation alone counts), but only
    // when the query can be counted from the index: no query or a `term`, and no
    // nested mapping, which would wrap the query in a non-nested filter. A shard
    // with no segment never starts collecting, and one with a `geohex_grid` anywhere
    // is not answered that way.
    let countable = match &source.query {
        None | Some(crate::dsl::Query::MatchAll { .. }) => !meta.mapping.has_nested(),
        Some(crate::dsl::Query::Term { .. }) => true,
        Some(_) => false,
    };
    let size_zero_early = (source.size == 0
        && (!source.aggs.is_empty() || !source.pipelines.is_empty())
        && source.post_filter.is_none()
        && source.min_score.is_none()
        && countable
        && !crate::aggs::bucket::geo_cell_hex::in_tree(&source.aggs)
        && !segments.is_empty())
    .then_some(true);
    let mut hits = Hits {
        total: top.total,
        exact: top.exact,
        max_score: top.max_score,
        hits: top.hits,
        aggregations,
        tracked: source.track_total_hits.is_some(),
        parts: None,
        total_as_int: source.total_as_int,
        typed_keys: source.typed_keys,
        // ALLOC: one entry a pipeline aggregation, bounded by the request's.
        pipelines: source.pipelines.clone(),
        // ALLOC: one entry a `meta`, bounded by the request's.
        metas: source.metas.clone(),
        source: source.source.clone(),
        // ALLOC: empty; resolved below when there are hits.
        fields: Vec::new(),
        // ALLOC: empty; explained below when asked.
        explanations: Vec::new(),
        // ALLOC: empty; filled below when the query names queries.
        matched: Vec::new(),
        named_scores: source.named_scores,
        highlight: None,
        meta: HitMeta {
            version: source.version,
            seq_no: source.seq_no_primary_term,
        },
        // ALLOC: empty; filled below when a nested query asks for inner hits.
        inner: Vec::new(),
        terminated_early: top.terminated.or(size_zero_early),
        suggest: Vec::new(),
    };
    hits.inner =
        crate::search_inner_hits::fill(&inner_plans, shard, &segments, &hits.hits, &cx, index)?;
    if let (Some(expand), Some(plan)) = (&expand, &collapse) {
        let searched = (source, &query);
        hits.inner = expand.fill(
            plan,
            (shard, &segments, &norms),
            searched,
            &hits,
            (&cx, index),
        )?;
    }
    // The fetch phase resolves the fields only when it has a hit to fetch.
    if !hits.hits.is_empty() {
        hits.fields = crate::fetch::script_fields::all(source, &meta.mapping)?;
        ltr_log.attach(shard, &segments, &mut hits)?;
        crate::percolate_slots::attach(shard, source.query.as_ref(), &cx, &mut hits)?;
    }
    if let Some(spec) = source.highlight.as_ref().filter(|_| !hits.hits.is_empty()) {
        hits.highlight =
            crate::percolate_highlight::plan(spec, shard, (source, &cx), &query, &hits)?;
    }
    if source.explain && !hits.hits.is_empty() {
        let searcher = IndexSearcher::new(&segments, &norms).map_err(ShardError::engine)?;
        hits.explanations = if knn_explained {
            hits.hits
                .iter()
                .map(|h| crate::knn::explain::explain(h.score.unwrap_or(0.0)))
                // ALLOC: one explanation a hit, at most the result window.
                .collect()
        } else {
            explain::explain_hits_with_cause(&searcher, &query, &hits.hits)
                .map_err(ShardError::lucene)?
        };
    }
    if !hits.hits.is_empty() {
        let queries = crate::search_named::queries(source);
        let searcher = IndexSearcher::new(&segments, &norms).map_err(ShardError::engine)?;
        hits.matched =
            crate::search_named::matched((&searcher, &shard.reader), &queries, &cx, &hits.hits)
                .map_err(|f| ShardError::of_query(shard_failure(f, index, &meta.uuid)))?;
    }
    Ok(hits)
}

pub(crate) use crate::search_query_fields::{has_points, scored_fields};

#[cfg(test)]
#[path = "search_tests.rs"]
mod tests;
