# Hybrid query

## Serves

The neural-search plugin's `hybrid` query and its normalization-processor, stage 1 of the hybrid-search plan (stage 2, RRF through score-ranker-processor, is [hybrid-rrf](../hybrid-rrf/SPEC.md)). Builds on [search-pipelines](../search-pipelines/SPEC.md).

## Change

A top-level `hybrid` query (one to five sub-queries, `filter`, `pagination_depth`) and a pipeline `phase_results_processors` entry `normalization-processor` with `min_max` or `l2` normalisation and `arithmetic_mean`, `geometric_mean` or `harmonic_mean` combination, with weights. Every shard answers each sub-query from one shard open; the coordinator normalises each sub-query over all shards' hits, combines per document, and merges by the fused score (ties: document id within a shard, then shard order). The float arithmetic is the plugin's, so scores agree to the last bit; the fixtures are recorded from stock 3.10.0 in `fixtures/compat/hybrid`. The hybrid `filter` is pushed into each `knn` sub-query as its pre-filter and wraps every other sub-query. A `filter_query` request processor adds to the hybrid's own filter. The total is the count of documents any sub-query matches.

Not changed: other query kinds, and searches with no hybrid query. Refused by name (501): `sort`, `post_filter`, aggregations, highlight, rescore, collapse, `explain`, `search_after`, `min_score`, `ltr_log`, point in time, named sub-queries, min_max bounds, `ignore_failure`, a second processor, a hybrid inside another query.

## Acceptance criteria

- AC-1: a hybrid search answers every document a sub-query matches, best fused score first.
- AC-2: a `pagination_depth` keeps that many hits a sub-query per shard, and the total still counts every match.
- AC-3: a page past the first needs a `pagination_depth`.
- AC-4: a hybrid search whose pipeline has no normalization-processor is 400.
- AC-5: what is not fused is refused by name (501).
- AC-6: weights that do not fit the sub-queries fail the search as the plugin's phase failure.
- AC-7: a hybrid query that is not the top-level query is refused.
- AC-8: a pipeline with a normalization-processor leaves other searches alone.
- AC-9: a cold hybrid search is 3 requests and 3 round trips, a warm one 0 (rows `search.hybrid.*` in `docs/request-budgets.md`).
- AC-10: the pipeline's other processors run around the fusion, and `filter_query` joins the hybrid filter.
- AC-11: a total turned off is not written.
- AC-12: every recorded stock fixture replays to the stock answer.
- AC-13: normalisation and combination give the plugin's scores, with extremes and norms taken over all shards.
- AC-14: the processor's configuration is checked and refused with the plugin's messages.
- AC-15: the coordinator fuses over the answering shards and orders ties by document, then shard.
- AC-16: a hybrid item of an `_msearch` is fused and gated as a search is.

## Test plan

AC-1 to AC-8, AC-10, AC-11: `crates/node/tests/it/hybrid.rs`, each red before its code. AC-9: `hybrid_budget.rs`. AC-12: `node_cluster.rs` replay (a wrong constant fails it). AC-13: `fusion_tests.rs` (MIN_SCORE changed to 0.002 failed three). AC-14: `search_pipeline.rs` in the reader tests. AC-15: `hybrid_fusion.rs` in the coordinator tests.

## S3 request budget

Unchanged, plus the pipeline resolve every hybrid search needs (one marker GET, `search_pipeline.resolve.requests`, no LIST; the budget test holds the pipeline in memory so the rows exclude it): sub-queries share one shard open, so a cold hybrid search costs the same 3 requests and 3 round trips as a one-query search and a warm one costs none. No LIST, no new request class. CPU: each sub-query is one search; the total adds one count pass over the sub-queries, which reuses the sub-queries' knn answers (each knn node runs once, held by `knn::stats` test `a_hybrid_with_a_tracked_total_runs_its_knn_node_once`).

## Switch

Search pipelines (the cluster setting `serverless.search.pipelines.enabled`) stay off by default, so the hybrid query is off until they are turned on. Turning them on makes every `_search` of a named index look up the index's default pipeline, which opens shard 0; on a multi-shard index that can be an open the search would not otherwise make, and no budget row measures it. Flipping the default needs that lookup to read a shard the search opens anyway, then a budget test with pipelines on. Unused, the hybrid query costs nothing.

## Risks

Score parity (held by the replay). Per-shard document placement differs from stock, so multi-shard fixtures use placement-independent scoring. The count pass reuses the knn answers of the sub-query passes.
