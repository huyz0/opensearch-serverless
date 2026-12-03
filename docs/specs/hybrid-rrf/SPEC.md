# Hybrid RRF

## Serves

Stage 2 of the hybrid-search plan: reciprocal rank fusion through the neural-search plugin's `score-ranker-processor`. Builds on [hybrid-query](../hybrid-query/SPEC.md).

## Change

A pipeline `phase_results_processors` entry `score-ranker-processor` with `combination.technique: rrf`, an optional `rank_constant` (1 to 10000, default 60) and optional `parameters.weights`. A hit's score in one sub-query is `1 / (rank_constant + rank + 1)` for its 0-based rank, computed as the plugin does, so scores agree to the last bit. With more than one shard, ranks are taken over every shard's hits for the sub-query (score descending, then document id, then shard order). A document's fused score is the sum over the sub-queries of score times weight; a sub-query that did not return it adds nothing. The merge orders by the fused score, ties by document within a shard, then by shard. The fixtures are recorded from stock 3.10.0 in `fixtures/compat/hybrid` (`hybrid-rrf-*`).

Not changed: the normalization-processor, and searches with no hybrid query. Still refused (501): `ignore_failure`, a second phase results processor, a normalization-processor together with a score-ranker-processor.

## Acceptance criteria

- AC-1: the score-ranker-processor with `technique: rrf` sets reciprocal rank fusion as the search's fusion, with its `rank_constant` and weights.
- AC-2: its configuration is checked and refused with the plugin's messages.
- AC-3: a rank scores `1 / (rank_constant + rank + 1)` rounded as the plugin rounds it.
- AC-4: ranks span every shard's hits, equal scores ordering by document, then shard.
- AC-5: weights multiply the ranks' scores, and a sub-query that did not return a document adds nothing.
- AC-6: weights that do not fit the sub-queries fail the search as the plugin's phase failure.
- AC-7: an assembled node answers every recorded RRF fixture as stock 3.10.0 did.
