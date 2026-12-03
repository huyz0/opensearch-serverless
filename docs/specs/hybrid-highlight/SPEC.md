# Hybrid highlight

## Serves

`highlight` on a `hybrid` search, one of the hybrid-search gaps after [hybrid-query](../hybrid-query/SPEC.md), [hybrid-rrf](../hybrid-rrf/SPEC.md), [hybrid-aggregations](../hybrid-aggregations/SPEC.md), [hybrid-post-filter](../hybrid-post-filter/SPEC.md) and [hybrid-min-score](../hybrid-min-score/SPEC.md).

## Change

A `highlight` was refused with 501. Each fused hit now carries the matches of every sub-query's terms, as the plugin does: each sub-query's shard pass plans the highlight, and the plans are joined into one: the fields of the request and one query that is a `should` of the sub-queries' queries (each `knn` sub-query contributes nothing to mark). The coordinator renders the page from that plan as for any search. A hit that no sub-query's terms mark has no `highlight`. The fixtures are recorded from stock 3.10.0 in `fixtures/compat/hybrid` (`hybrid-highlight-*`). No blob requests and no shard passes are added; the highlight runs on the page's hits only.

A sub-query that matches nothing on a shard adds no clause there, so with `require_field_match: false` a term of such a sub-query is not marked where stock marks it. A scroll or a one-shard `_count` over a hybrid query reaches the shard without a fusion and highlights the unfused union. `highlight_query` is not served for any query by this node, so it is refused for a hybrid one as well. Still refused (501) with a hybrid query: `sort`, rescore, collapse, `explain`, `search_after`, `ltr_log`, point in time.

## Acceptance criteria

- AC-1: a hit is highlighted with the terms of every sub-query, not only the first.
- AC-2: it holds with a `knn` sub-query, other tags, a page, a hybrid filter and depth, a post filter and over three shards, as stock does.
