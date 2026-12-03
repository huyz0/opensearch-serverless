# 0115: A hybrid query is fused at the coordinator, over one shard open

**Status:** Accepted after two independent reviews, 2026-12-03 (subagents briefed with the diff and the spec, not the author's reasoning; both found the cost of the pipeline resolve and unreserved fusion copies, which are fixed, and one the `_msearch` bypass, also fixed).

## Context

The neural-search `hybrid` query scores each of up to five sub-queries, then a search pipeline's normalization-processor normalises each sub-query's scores over every shard's hits and combines them per document. Stock scores must agree to the last bit ([spec](../specs/hybrid-query/SPEC.md), fixtures recorded from 3.10.0). The extremes (min_max) and the norm (l2) need every shard's hits, so no shard can fuse alone.

## Decision

1. Each shard answers every sub-query from one open and keeps `pagination_depth` hits per sub-query; the coordinator takes the lists, normalises and combines, and merges by the fused score. A hybrid search always goes through the coordinator merge, even over one shard.
2. The total is the count of documents any sub-query matches, from one count pass over a `bool.should` of the sub-queries.
3. The hybrid `filter` is pushed into each `knn` sub-query as its pre-filter, and wraps the others.
4. A hybrid search needs a pipeline with a normalization-processor; without one it is refused (400). The `hybrid` query is itself a top-level query only, and what is not fused is refused by name (501).
5. Search pipelines stay off by default, so the hybrid query is off until they are turned on: the default-pipeline lookup that every `_search` makes when they are on opens shard 0, which is an extra open on a multi-shard index and is not yet measured.

## Consequences

- S3 requests: no new request class and no LIST; a cold hybrid search is the 3 requests and 3 round trips of a one-query search, plus the pipeline resolve (one marker GET) a stored pipeline costs. Memory: the shard reservation covers (sub-queries + 2) windows.
- CPU: the count pass runs the sub-queries again, `knn` included, when the total is tracked. Sharing the answers is a follow-up.
- Ruled out for now: sort, `post_filter`, aggregations, highlight, rescore, collapse, `explain`, `search_after`, `min_score`, point in time, named sub-queries, min_max bounds, RRF.
