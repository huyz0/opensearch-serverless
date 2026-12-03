# Hybrid min_score

## Serves

`min_score` on a `hybrid` search, one of the hybrid-search gaps after [hybrid-query](../hybrid-query/SPEC.md), [hybrid-rrf](../hybrid-rrf/SPEC.md), [hybrid-aggregations](../hybrid-aggregations/SPEC.md) and [hybrid-post-filter](../hybrid-post-filter/SPEC.md).

## Change

A `min_score` was refused with 501. It now cuts the fused scores, as the plugin does: the sub-queries and the aggregations are not cut, the fusion runs over every hit, and a hit whose fused score is below the minimum is dropped afterwards (a score equal to it passes). The total counts the fused hits that remain, so it can be below the union's size and is exact; with the total off none is written. A tracked bound caps it as for any search (more passing hits than the bound: the bound as a lower bound), and the count covers only the fused window, at most five times the depth on a shard. The best score of an empty result is 0. The shard passes drop the `min_score` (a raw score is not what it applies to); the coordinator carries it in the fusion, cuts each shard's fused order and sums those counts. With `size: 0` and no `pagination_depth` no hit is fused and the total stays the union's, as in stock. The fixtures are recorded from stock 3.10.0 in `fixtures/compat/hybrid` (`hybrid-min-score-*`). No blob requests and no shard passes are added; the cut is one comparison for each fused hit.

Only the `_search` and `_msearch` paths fuse: a one-shard `_count`, a point in time and a scroll over a hybrid query reach the shard without a fusion and ignore `min_score`. Still refused (501) with a hybrid query: `sort`, highlight, rescore, collapse, `explain`, `search_after`, `ltr_log`, point in time.

## Acceptance criteria

- AC-1: hits whose fused score is below the minimum are dropped, and one equal to it passes.
- AC-2: the total counts the fused hits that passed, and is 0, with a best score of 0, when none does.
- AC-3: the sub-queries and the aggregations are not cut by it.
- AC-4: it applies to reciprocal rank fusion, to a page, a depth and a post filter, and over three shards as stock does.
