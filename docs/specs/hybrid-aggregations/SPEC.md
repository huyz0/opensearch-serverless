# Hybrid aggregations

## Serves

Aggregations and sibling pipeline aggregations on a `hybrid` search, one of the hybrid-search gaps left after [hybrid-query](../hybrid-query/SPEC.md) and [hybrid-rrf](../hybrid-rrf/SPEC.md).

## Change

A hybrid search's `aggs` run once on each shard over every document any sub-query matches (the hybrid `filter` applied), as the plugin does: not the page, not a sub-query's `pagination_depth`. The shard runs them in the pass that counts the total, which already walks the sub-queries as one `should`; the sub-queries' own passes carry none. The coordinator reduces them over the shards as for any search. A search with `track_total_hits: false` and aggregations still makes that one pass, and writes no total. The fixtures are recorded from stock 3.10.0 in `fixtures/compat/hybrid` (`hybrid-aggs-*`).

With `size: 0` the aggregations are the answer; only `max_score` differs from stock (see compatibility.md). Cost: no blob requests. With a tracked total there is no extra shard pass; without one, the aggregations add one pass over the matches.

Not changed: other query kinds. Still refused (501) with a hybrid query: `sort`, `post_filter`, highlight, rescore, collapse, `explain`, `search_after`, `min_score`, `ltr_log`, point in time.

## Acceptance criteria

- AC-1: aggregations count every document a sub-query matches, not the page or the depth.
- AC-2: they are written with the total turned off, and not written when none are asked.
- AC-3: the hybrid `filter` narrows them, and a `knn` sub-query adds only the documents it kept.
- AC-4: sibling pipeline aggregations are computed over them.
- AC-5: over several shards they are reduced over every shard's matches.
