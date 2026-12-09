//! The top documents of a query on one shard: `TopDocsCollectorContext`'s
//! score and field collectors (server/src/main/java/org/opensearch/search/query/)
//! at OpenSearch 3.10.0, shared by a search's own hits and each `top_hits`.

use std::collections::HashMap;

use lucene_search::collector::{ScoreMode, ScoringCollector, TopDocsCollector, TotalHitsRelation};
use lucene_search::field_norms::FieldNorms;
use lucene_search::index_searcher::IndexSearcher;
use lucene_search::multi_segment::{OpenSegment, search_boolean_query_multi_segment_min_score};
use lucene_search::terminate::search_sorted_until;
use lucene_search::top_field::{
    FieldDoc, SortField, search_sorted_escalating, search_sorted_min_score,
};
use lucene_search::{BooleanQuery, ScoreDoc, TotalHits};
use oss_blob::BlobStore;

use crate::OpenShard;
use crate::search::{Hit, ShardError, SortValue, SortValues, reported};
use crate::search_sort::KeyKind;

/// One shard's top documents for a query: the count and the hits after `from`.
pub(crate) struct Top {
    /// How many documents matched, exactly when `exact`.
    pub total: u64,
    /// Whether `total` is exact rather than a lower bound.
    pub exact: bool,
    /// Whether `terminate_after` ended the collection; `None` without it.
    pub terminated: Option<bool>,
    /// The best score of the window; `None` when sorted by fields.
    pub max_score: Option<f32>,
    /// The hits after `from`, at most the window less `from`.
    pub hits: Vec<Hit>,
}

/// What a search's collectors are asked besides the window.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct TopOptions {
    /// `min_score`: `MinimumScoreCollector` around the collectors.
    pub min_score: Option<f32>,
    /// `track_scores`: a `MaxScoreCollector` beside a field sort's collector.
    pub track_scores: bool,
    /// `terminate_after`: `EarlyTerminatingCollector` in front of the
    /// collectors; 0 is off.
    pub terminate_after: u64,
}

impl TopOptions {
    /// What `source` asks of the collectors.
    pub(crate) fn of(source: &crate::dsl::SearchSource) -> Self {
        Self {
            min_score: source.min_score,
            track_scores: source.track_scores,
            terminate_after: source.terminate_after,
        }
    }
}

/// Collects the top `window` documents of `query` in `sort` (by score when
/// `None`), counting matches exactly up to `limit`, and drops the first
/// `from`. `after` resumes a sorted page.
#[allow(clippy::too_many_arguments)]
pub(crate) fn collect_top<S: BlobStore + 'static>(
    segments: &[OpenSegment<'_>],
    shard: &OpenShard<S>,
    norms: &[Option<&HashMap<String, FieldNorms<'_>>>],
    query: &BooleanQuery,
    sort: Option<&(Vec<SortField>, Vec<KeyKind>)>,
    window: usize,
    from: usize,
    limit: u64,
    after: Option<&FieldDoc>,
    options: TopOptions,
) -> Result<Top, ShardError> {
    // The sorted, `min_score` and `terminate_after` searches score without
    // the searcher's rewrite, so a leaf only it rewrites (a common terms or
    // more like this query) is rewritten here first.
    let rewritten;
    let query = if sort.is_some() || options.min_score.is_some() || options.terminate_after > 0 {
        let searcher = IndexSearcher::new(segments, norms).map_err(ShardError::lucene)?;
        let ctx = lucene_search::values_source::ValuesContext::new(&searcher);
        // ALLOC: one rewritten copy of the query, when a leaf moved.
        rewritten = lucene_search::rescorer::rewrite_rescore_clauses(query, &ctx)
            .map_err(ShardError::lucene)?;
        rewritten.as_ref().unwrap_or(query)
    } else {
        query
    };
    if options.terminate_after > 0 {
        if window == 0 {
            return collect_count_cutoff(segments, norms, query, limit, options);
        }
        return collect_terminated(
            segments,
            shard,
            norms,
            query,
            (window, from, limit),
            options.terminate_after,
        );
    }
    match sort {
        Some((keys, kinds)) if window > 0 => {
            let top = if options.track_scores || crate::search_slices::max_slices() < 2 {
                search_sorted_min_score(
                    segments,
                    shard.reader.segment_readers(),
                    query,
                    norms,
                    keys,
                    window,
                    limit,
                    after,
                    options.track_scores,
                    &[],
                    options.min_score,
                )
            } else {
                search_sorted_escalating(
                    segments,
                    shard.reader.segment_readers(),
                    query,
                    norms,
                    keys,
                    (window, limit),
                    after,
                    options.min_score,
                    crate::search_slices::escalation(),
                )
            }
            .map_err(ShardError::lucene)?;
            let max_score =
                (options.track_scores && !top.max_score.is_nan()).then_some(top.max_score);
            let score_at = kinds.iter().position(|k| *k == KeyKind::Score);
            let hits = top
                .hits
                .iter()
                .skip(from)
                .map(|h| sorted_hit(h, kinds, score_at))
                // ALLOC: one hit a result, at most MAX_RESULT_WINDOW.
                .collect();
            let (total, exact) = reported(top.total.value, top.total.relation, limit);
            Ok(Top {
                total,
                exact,
                terminated: None,
                max_score,
                hits,
            })
        }
        // No hits wanted (`size: 0`, an aggregation's usual shape): matches
        // are only counted, and only until the count is past `limit`.
        _ if window == 0 && options.min_score.is_none() => {
            let searcher = IndexSearcher::new(segments, norms).map_err(ShardError::lucene)?;
            let mut counter = CountUpTo::new(limit);
            searcher
                .search_collector(query, &mut counter)
                .map_err(ShardError::lucene)?;
            let (total, exact) = reported(counter.counted, counter.relation(), limit);
            Ok(Top {
                total,
                exact,
                terminated: None,
                max_score: None,
                // ALLOC: empty.
                hits: Vec::new(),
            })
        }
        _ => {
            let scored;
            let mut collector = TopDocsCollector::with_total_hits_threshold(window, limit);
            let (top, counted): (&[ScoreDoc], TotalHits) = match options.min_score {
                Some(min) => {
                    let (docs, counted) = search_boolean_query_multi_segment_min_score(
                        segments, query, norms, window, limit, min,
                    )
                    .map_err(ShardError::lucene)?;
                    scored = docs;
                    (&scored, counted)
                }
                None => {
                    let searcher =
                        IndexSearcher::new(segments, norms).map_err(ShardError::lucene)?;
                    match crate::search_slices::max_slices() {
                        0 | 1 => {
                            searcher
                                .search_collector(query, &mut collector)
                                .map_err(ShardError::lucene)?;
                            (collector.top_docs(), collector.total_hits())
                        }
                        _ => {
                            let manager = crate::search_slices::TopManager { window, limit };
                            let (docs, counted) = searcher
                                .search_manager_escalating(
                                    query,
                                    &manager,
                                    crate::search_slices::escalation(),
                                )
                                .map_err(ShardError::lucene)?;
                            scored = docs;
                            (&scored, counted)
                        }
                    }
                }
            };
            let (total, exact) = reported(counted.value, counted.relation, limit);
            Ok(Top {
                total,
                exact,
                terminated: None,
                max_score: top.first().map(|h| h.score),
                hits: top
                    .iter()
                    .skip(from)
                    .map(|h| Hit {
                        doc: h.doc_id,
                        score: Some(h.score),
                        // ALLOC: empty.
                        sort: SortValues::new(),
                    })
                    // ALLOC: one hit a result, at most MAX_RESULT_WINDOW.
                    .collect(),
            })
        }
    }
}

/// Counts through one match beyond the cutoff to distinguish a full count
/// from early termination. Min-score filtering precedes the cutoff.
fn collect_count_cutoff(
    segments: &[OpenSegment<'_>],
    norms: &[Option<&HashMap<String, FieldNorms<'_>>>],
    query: &BooleanQuery,
    limit: u64,
    options: TopOptions,
) -> Result<Top, ShardError> {
    let (observed, terminated) = crate::search_terminate::count(
        segments,
        norms,
        query,
        options.min_score,
        options.terminate_after,
    )?;
    let (total, exact) = reported(observed, TotalHitsRelation::EqualTo, limit);
    Ok(Top {
        total,
        exact,
        terminated: Some(terminated),
        max_score: None,
        // ALLOC: empty.
        hits: Vec::new(),
    })
}

/// The top `window` of the first `n` matches in index order, by score:
/// `terminate_after`'s collector chain. The caller has refused what it does
/// not serve (a sort, `min_score`, a window of 0, a total below `n`).
fn collect_terminated<S: BlobStore + 'static>(
    segments: &[OpenSegment<'_>],
    shard: &OpenShard<S>,
    norms: &[Option<&HashMap<String, FieldNorms<'_>>>],
    query: &BooleanQuery,
    (window, from, limit): (usize, usize, u64),
    n: u64,
) -> Result<Top, ShardError> {
    let keys = [SortField::score()];
    let (top, cut) = search_sorted_until(
        segments,
        shard.reader.segment_readers(),
        query,
        norms,
        &keys,
        window,
        None,
        false,
        n,
    )
    .map_err(ShardError::lucene)?;
    let scored: Vec<Hit> = top
        .hits
        .iter()
        .map(|h| {
            let mut hit = sorted_hit(h, &[KeyKind::Score], Some(0));
            // ALLOC: empty; a search by score carries no sort values.
            hit.sort = SortValues::new();
            hit
        })
        // ALLOC: one hit a result, at most MAX_RESULT_WINDOW.
        .collect();
    let max_score = scored.first().and_then(|h| h.score);
    let hits = scored.into_iter().skip(from).collect();
    let (total, exact) = reported(cut.collected, TotalHitsRelation::EqualTo, limit);
    Ok(Top {
        total,
        exact,
        terminated: Some(cut.terminated),
        max_score,
        hits,
    })
}

pub(crate) fn sorted_hit(h: &FieldDoc, kinds: &[KeyKind], score_at: Option<usize>) -> Hit {
    let value = |i: usize| h.values.get(i).copied().unwrap_or(0);
    let score_of = |i: usize| f32::from_bits(u32::try_from(value(i)).unwrap_or(0));
    let sort = kinds
        .iter()
        .enumerate()
        .map(|(i, kind)| match kind {
            KeyKind::Score => SortValue::Score(score_of(i)),
            KeyKind::Numeric => SortValue::Long(value(i)),
            KeyKind::Float => SortValue::Float(lucene_util::numeric_utils::sortable_int_to_float(
                i32::try_from(value(i)).unwrap_or(0),
            )),
            KeyKind::Script | KeyKind::Double => SortValue::Double(
                lucene_util::numeric_utils::sortable_long_to_double(value(i)),
            ),
            KeyKind::Term => SortValue::Term(h.terms.get(i).cloned().flatten()),
            KeyKind::Ip => SortValue::Ip(h.terms.get(i).cloned().flatten()),
        })
        // ALLOC: inline for two keys, else one allocation, at most MAX_SORT_KEYS values.
        .collect();
    Hit {
        doc: h.doc,
        score: score_at.map(score_of),
        sort,
    }
}

/// A field sort's hits carry no score; `track_scores` has each one scored,
/// as `TopFieldCollector.populateScores` does.
pub(crate) fn populate_scores(
    segments: &[OpenSegment<'_>],
    norms: &[Option<&HashMap<String, FieldNorms<'_>>>],
    query: &BooleanQuery,
    sort: Option<&(Vec<SortField>, Vec<KeyKind>)>,
    top: &mut Top,
    track_scores: bool,
) -> Result<(), ShardError> {
    let Some((_, kinds)) = sort.filter(|_| track_scores) else {
        return Ok(());
    };
    if kinds.contains(&KeyKind::Score) || top.hits.is_empty() {
        return Ok(());
    }
    let searcher = IndexSearcher::new(segments, norms).map_err(ShardError::lucene)?;
    let scored = crate::fetch::explain::explain_hits_with_cause(&searcher, query, &top.hits)
        .map_err(ShardError::lucene)?;
    for (hit, e) in top.hits.iter_mut().zip(&scored) {
        hit.score = Some(e.value);
    }
    Ok(())
}

/// Counts matches, exactly up to `limit` and then one more, and stops the
/// scorers there: `EmptyTopDocsCollectorContext`'s `TotalHitCountCollector`
/// behind an `EarlyTerminatingCollector` at the `track_total_hits` count. Once
/// past `limit` it asks for scores no document can reach, so a scorer that
/// prunes (a constant-score walk, block-max) skips the rest of each segment
/// instead of counting it.
pub(crate) struct CountUpTo {
    limit: u64,
    /// Matches seen so far; past `limit` it is a lower bound.
    pub(crate) counted: u64,
}

impl CountUpTo {
    /// A counter that counts exactly up to `limit`.
    pub(crate) fn new(limit: u64) -> Self {
        Self { limit, counted: 0 }
    }

    fn past(&self) -> bool {
        self.counted > self.limit
    }

    /// Whether [`Self::counted`] is exact.
    pub(crate) fn relation(&self) -> TotalHitsRelation {
        if self.past() {
            TotalHitsRelation::GreaterThanOrEqualTo
        } else {
            TotalHitsRelation::EqualTo
        }
    }
}

impl ScoringCollector for CountUpTo {
    fn collect(&mut self, _doc_id: i32, _score: f32) {
        self.counted = self.counted.saturating_add(1);
    }

    fn min_competitive_score(&self) -> Option<f32> {
        self.past().then_some(f32::INFINITY)
    }

    fn score_mode(&self) -> ScoreMode {
        // An exact count of everything can prune nothing.
        if self.limit == u64::MAX {
            ScoreMode::CompleteNoScores
        } else {
            ScoreMode::TopScores
        }
    }

    fn constant_score_hits_needed(&self) -> Option<u64> {
        (self.limit < u64::MAX).then(|| self.limit.saturating_add(1).saturating_sub(self.counted))
    }

    fn count_losing_hits(&mut self, n: u64, _score: f32) -> bool {
        self.counted = self.counted.saturating_add(n);
        true
    }

    fn add_hits(&mut self, n: u64) -> bool {
        self.counted = self.counted.saturating_add(n);
        true
    }

    fn collect_range(&mut self, min: i32, max: i32, _score: f32) {
        let n = u64::try_from(max.saturating_sub(min)).unwrap_or(0);
        self.counted = self.counted.saturating_add(n);
    }
}

#[cfg(test)]
#[path = "search_top_count_tests.rs"]
mod count_tests;
