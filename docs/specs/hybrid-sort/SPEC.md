# Hybrid sort

## Serves

`sort` and `search_after` on a `hybrid` search, one of the hybrid-search gaps after [hybrid-query](../hybrid-query/SPEC.md), [hybrid-rrf](../hybrid-rrf/SPEC.md), [hybrid-aggregations](../hybrid-aggregations/SPEC.md), [hybrid-post-filter](../hybrid-post-filter/SPEC.md), [hybrid-min-score](../hybrid-min-score/SPEC.md) and [hybrid-highlight](../hybrid-highlight/SPEC.md).

## Change

A `sort` was refused with 501. As in stock 3.10.0, a sort by a field fuses nothing: the page is the union of the sub-queries' own top hits (depth per sub-query, as without a sort) ordered by the sort values, and `_score` is null. The shard passes are the same as for a fused search; the coordinator skips the fusion and merges by sort values as for any sorted search. `search_after` pages that order. `post_filter`, aggregations and a hybrid filter compose as they do unsorted. A sort by `_score` alone, descending, stays fused and ordered by the fused score (the merge takes no sort for it). The fixtures are recorded from stock 3.10.0 in `fixtures/compat/hybrid` (`hybrid-sort-*`). No blob requests and no shard passes are added.

Over several shards stock writes a `max_score` that depends on placement; the fixtures normalise it, and this node writes null. Still refused (501) with a hybrid query: a sort by `_score` ascending, `min_score` or `track_scores` with a sort, `search_after` without a sort by fields, rescore, collapse, `explain`, `ltr_log`, point in time.

## Acceptance criteria

- AC-1: a field sort orders the sub-queries' own hits by sort value, with a null `_score` and the total of every match.
- AC-2: `search_after` pages that order, with a depth, a post filter, aggregations and a filter, over one and three shards, as stock does.
- AC-3: a sort by `_score` alone, descending, is fused and ordered by the fused score over three shards; the combinations stock refuses or this node does not serve are refused by name with 501.
