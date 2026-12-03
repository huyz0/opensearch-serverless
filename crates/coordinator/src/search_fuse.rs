//! The fusion of a hybrid search's sub-query scores across its shards.

use crate::search::{SearchFailure, Shards};

/// A shard's hits as (hit number, score), in merge order.
type Order = Vec<(usize, f32)>;

/// Fuses the sub-query scores of every answering shard's hits: the shards'
/// hits take their fused scores, and each shard's hits come back in the
/// order the merge takes them, as (hit number, score), best first with ties
/// in document order.
pub(crate) fn fuse_shards<T: Shards>(
    t: &T,
    queries: &mut [Option<T::Query>],
    fusion: &oss_reader::fusion::Fusion,
) -> Result<Vec<Option<Order>>, SearchFailure<T::Error>> {
    use oss_reader::fusion::ShardLists;
    let mut sub_queries = 0;
    // ALLOC: one entry an answering shard, each at most five lists of the pagination depth.
    let lists: Vec<Option<ShardLists>> = queries
        .iter()
        .map(|q| {
            let found = t.hits(q.as_ref()?);
            let parts = found.parts.as_ref()?;
            sub_queries = sub_queries.max(parts.lists.len());
            Some(ShardLists {
                hits: found.hits.len(),
                lists: parts.lists.clone(),
                docs: if fusion.rank_constant.is_some() {
                    found.hits.iter().map(|h| h.doc).collect() // ALLOC: one doc id a kept hit, at most depth a shard
                } else {
                    Vec::new() // ALLOC: empty, no allocation
                },
            })
        })
        // ALLOC: one entry an answering shard, each at most five lists of the pagination depth.
        .collect();
    // ALLOC: one entry an answering shard, each at most five lists of the pagination depth.
    let answered: Vec<bool> = lists.iter().map(Option::is_some).collect();
    let present: Vec<ShardLists> = lists.into_iter().flatten().collect();
    let mut scores = fusion
        .fuse(&present, sub_queries)
        .map_err(SearchFailure::Fusion)?
        .into_iter();
    // ALLOC: one entry an answering shard, each at most five lists of the pagination depth.
    let mut out = Vec::with_capacity(queries.len());
    for (query, answered) in queries.iter_mut().zip(answered) {
        let (Some(query), true) = (query.as_mut(), answered) else {
            out.push(None);
            continue;
        };
        let fused = scores.next().unwrap_or_default();
        t.set_scores(query, &fused);
        // ALLOC: one entry an answering shard, each at most five lists of the pagination depth.
        let docs: Vec<i32> = t.hits(query).hits.iter().map(|h| h.doc).collect();
        // ALLOC: one entry an answering shard, each at most five lists of the pagination depth.
        let mut order: Vec<(usize, f32)> = fused.iter().copied().enumerate().collect();
        order.sort_by(|a, b| {
            b.1.total_cmp(&a.1).then_with(|| {
                docs.get(a.0)
                    .copied()
                    .unwrap_or_default()
                    .cmp(&docs.get(b.0).copied().unwrap_or_default())
            })
        });
        if let Some(min) = fusion.min_score {
            order.retain(|&(_, score)| score >= min);
        }
        out.push(Some(order));
    }
    Ok(out)
}

/// The merged total of the hits a `min_score` kept, held to the tracked
/// bound: past it, the bound as a lower bound.
pub(crate) fn cap_total<P>(merged: &mut crate::reduce::hits::Merged<P>, up_to: Option<i64>) {
    use crate::reduce::hits::{ACCURATE, DEFAULT_TRACK_TOTAL_HITS_UP_TO, Relation};
    let bound = up_to.unwrap_or(DEFAULT_TRACK_TOTAL_HITS_UP_TO);
    if let Ok(cap) = u64::try_from(bound)
        && bound > 0
        && bound != ACCURATE
        && merged.total > cap
    {
        merged.total = cap;
        merged.relation = Relation::AtLeast;
    }
}

/// With a `collapse`, the (shard, hit) of the best fused hit of each group
/// over every shard, ties by shard and then hit; `None` without one.
pub(crate) fn group_winners<T: Shards>(
    t: &T,
    queries: &[Option<T::Query>],
    fused: &[Option<Vec<(usize, f32)>>],
) -> Option<std::collections::HashSet<(usize, usize)>> {
    // ALLOC: one entry a fused hit, at most five times the pagination depth a shard.
    let mut all: Vec<(f32, usize, usize)> = Vec::new();
    let mut any = false;
    for (shard, query) in queries.iter().enumerate() {
        let (Some(query), Some(order)) = (query, fused.get(shard).and_then(Option::as_ref)) else {
            continue;
        };
        any |= t
            .hits(query)
            .parts
            .as_ref()
            .is_some_and(|p| p.keys.is_some());
        all.extend(order.iter().map(|&(at, score)| (score, shard, at)));
    }
    if !any {
        return None;
    }
    all.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    let mut seen = std::collections::HashSet::new();
    // ALLOC: one entry a group, at most the fused hits.
    let mut winners = std::collections::HashSet::new();
    for (_, shard, at) in all {
        let key = queries
            .get(shard)
            .and_then(Option::as_ref)
            .and_then(|q| t.hits(q).parts.as_ref()?.keys.as_ref()?.get(at).cloned())
            .flatten();
        if seen.insert(key) {
            winners.insert((shard, at));
        }
    }
    Some(winners)
}
