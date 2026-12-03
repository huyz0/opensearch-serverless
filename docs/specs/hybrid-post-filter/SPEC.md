# Hybrid post_filter

## Serves

`post_filter` on a `hybrid` search, one of the hybrid-search gaps after [hybrid-query](../hybrid-query/SPEC.md), [hybrid-rrf](../hybrid-rrf/SPEC.md) and [hybrid-aggregations](../hybrid-aggregations/SPEC.md).

## Change

A `post_filter` was refused with 501. It now applies to every sub-query's hits before they are normalised and fused, and to the total, but not to the aggregations, as the plugin does. That needs no new code beyond dropping the refusal: each sub-query's own shard pass already carries the search's `post_filter`, and so does the pass that counts the total. Fusing over the filtered hits is what makes a filtered search's scores differ from the unfiltered one's (a sub-query's best surviving hit is normalised as its best). The fixtures are recorded from stock 3.10.0 in `fixtures/compat/hybrid` (`hybrid-post-filter-*`). A `knn` query inside the `post_filter` is refused (400) as for any search, where stock runs it. No blob requests are added and no pass is added.

Still refused (501) with a hybrid query: `sort`, highlight, rescore, collapse, `explain`, `search_after`, `min_score`, `ltr_log`, point in time.

## Acceptance criteria

- AC-1: a post filter narrows the hits and the total, and leaves the aggregations alone.
- AC-2: a filtered search is normalised over the filtered hits, with a page, a depth, a hybrid filter, a `knn` sub-query, the total off, and over three shards.
