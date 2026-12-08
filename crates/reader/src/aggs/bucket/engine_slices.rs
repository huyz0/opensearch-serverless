//! How many slices an aggregation pass splits the shard's segments into
//! (`serverless.search.segment_slices`, [ADR 0174]).
//!
//! The split is decided before the pass, from the tree and the shard: only a
//! tree [`is_reducible`] admits, over enough documents that the hand-off to
//! other threads and the merge of the slices' buckets are small beside the
//! scan, and never a tree the engine answers from the points' bounds. The
//! slices are contiguous runs of segments with about equal documents.
//!
//! [ADR 0174]: ../../../../../docs/adr/0174-metric-and-histogram-aggregations-split-across-idle-cores-behind-a-setting.md

use lucene_aggs::agg_reduce::is_reducible;
use lucene_aggs::bucket_aggs::AggNode;
use lucene_search::BooleanQuery;
use lucene_search::multi_segment::OpenSegment;

use crate::search_slices::slices_now;

/// Fewest documents a pass is estimated to match before it splits: below
/// this the scan is short beside the hand-off.
const MIN_DOCS: u64 = 65_536;

/// The slices of a pass over `segments`, each a run of segment indexes; one
/// slice (the whole shard in order) when the pass does not split.
pub(super) fn plan(
    segments: &[OpenSegment<'_>],
    query: &BooleanQuery,
    nodes: &[AggNode],
) -> Vec<Vec<usize>> {
    // ALLOC: one index a segment: the whole shard in one slice.
    let whole = || vec![(0..segments.len()).collect::<Vec<usize>>()];
    let k = slices_now().min(segments.len() / 2);
    if k < 2 || !is_reducible(nodes) || counted_from_points(nodes) {
        return whole();
    }
    if lucene_search::slices::estimated_matches(segments, query) < MIN_DOCS {
        return whole();
    }
    contiguous(segments, k)
}

/// A tree of childless `date_histogram`s and `range`s, which the engine
/// counts from the points of a segment with no document read.
fn counted_from_points(nodes: &[AggNode]) -> bool {
    nodes.iter().all(|n| {
        matches!(
            n,
            AggNode::DateHistogram { subs, .. } | AggNode::Range { subs, .. } if subs.is_empty()
        )
    })
}

/// `k` runs of consecutive segments, each of about the shard's documents
/// over `k`; every segment in exactly one, none empty.
fn contiguous(segments: &[OpenSegment<'_>], k: usize) -> Vec<Vec<usize>> {
    let docs = |s: &OpenSegment<'_>| u64::try_from(s.max_doc.unwrap_or(0)).unwrap_or(0).max(1);
    let total: u64 = segments.iter().map(docs).fold(0, u64::saturating_add);
    let k64 = u64::try_from(k).unwrap_or(1);
    // ALLOC: k runs, one index a segment.
    let mut out: Vec<Vec<usize>> = Vec::with_capacity(k);
    let mut run = Vec::new();
    let mut taken = 0u64;
    for (i, s) in segments.iter().enumerate() {
        run.push(i);
        taken = taken.saturating_add(docs(s));
        let made = out.len().saturating_add(1);
        let left = segments.len().saturating_sub(i.saturating_add(1));
        let wanted = k.saturating_sub(made);
        let share = u64::try_from(made).unwrap_or(u64::MAX);
        if made < k && taken.saturating_mul(k64) >= total.saturating_mul(share) && left >= wanted {
            out.push(std::mem::take(&mut run));
        }
    }
    if !run.is_empty() {
        out.push(run);
    }
    out
}
