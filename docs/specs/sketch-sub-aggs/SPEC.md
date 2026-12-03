# Sketch metrics under bucket aggregations

## Serves

`cardinality`, `percentiles`, `percentile_ranks` and `median_absolute_deviation` as sub-aggregations of `terms`, `histogram`, `date_histogram`, `range`, `date_range`, `filters`, `filter`, `missing`, `nested` and the other bucket aggregations that hold scalar metrics. This node refused them by name. Dashboards sends them constantly: a Unique Count or Percentiles split by a date histogram or by terms.

## Change

The engine already keeps one sketch per owning bucket: a HyperLogLog++ for `cardinality`, a `MergingDigest` for the others. `oss-reader` now:
- accepts these metrics under a bucket aggregation (a `composite` still takes only scalar metrics and `top_hits`);
- reads each owning bucket's sketch from the engine's result, as `CardinalityAggregator.buildAggregation(owningBucketOrd)` and `AbstractTDigestPercentilesAggregator.buildAggregation` build it, and gives a bucket with no value the empty one (`metric/sketch_subs.rs`).

Reduce and rendering are unchanged: a bucket's value reduces and is written as the same metric at the top level does, on the shard and at the coordinator.

### Memory

Chosen by two independent design reviews, which agreed (2026-12-03): reserve up front, as ADR 0004 asks, with a tighter bucket bound and no new blob request.

- Each bucket a sub-aggregation can sit under reserves its sketch at its largest size, beside what every sub-aggregation's bucket holds:
  - `cardinality`: `hll::sketch_bytes(p)` (the engine's sketch, the shard's and the written form), a reduce's `2^p` registers, and, over a keyword field, a bit a term.
  - `percentiles`, `percentile_ranks`, `median_absolute_deviation`: the engine's `MergingDigest` (centroids and buffer, 16 bytes a slot, and the buffer's 4-byte order), which the shard's value takes over, and a reduce's digest with full buffers: about 44.5 KB at compression 100. The merge's sort keys, and `median_absolute_deviation`'s deviations digest, are made one at a time and are held once by `state_bytes`.
  - A keyword `cardinality` under a bucket also reserves its field's global ordinals and term buffers once, as one at the top level does.
- How many buckets: as before, at most the field's values and the bucket limit. A `histogram` or `date_histogram` of an integer, `long` or `date` field also takes at most the intervals the field's span crosses, plus two. The span is read from each segment's doc-values metadata, `min + gcd * (2^bits - 1)` or a table's entries, which is already in memory. A segment whose values are block-encoded gives no span, and the old bound stands. Calendar intervals take their shortest length: half an hour, 23 hours, and 6, 27, 88 and 364 days each less an hour. A zone that skipped a whole day, as Samoa did in 2011, shortens a week, month, quarter or year by that day. A fixed interval in a region zone is rounded in local time, so a daylight-saving gap can shorten a bucket, and it gives no span bound. Under a parent bucket, the span bounds each parent's own buckets, and the field's values bound them all. This bound applies to every sub-aggregation of a histogram, not only sketches.
- A request whose reservation does not fit the query pool is refused before searching, with the existing 429 `circuit_breaking_exception`.

**Differs:** stock makes each sketch only when its bucket first sees a value, and does not count digests against a breaker. So a request that stock serves can be refused here when its buckets' worst case does not fit. That happens with many buckets over a large field span, or a keyword `terms` over many terms (listed in compatibility.md).

**Follow-ups, not in this change:**
- Narrow a date histogram's bound by the query's range on its field (Dashboards always sends one): done in docs/specs/query-range-bound.
- Enforce the engine's existing `lucene_util::memory` scope with a counting allocator, behind a setting, so the reservation can follow what is actually made.

## Acceptance criteria

- AC-1: under a `histogram`, a keyword `terms` and a `range`, each bucket answers its own `percentiles`, `percentile_ranks`, `cardinality` (of a number and of a keyword) and `median_absolute_deviation`, computed from that bucket's documents alone.
- AC-2: a histogram's sub-aggregations reserve for the buckets its field's span allows: 53 for intervals of 5 over a field whose metadata states 0 to 255, and the field's 200 values for intervals of 1. The bound is never below the buckets with documents a search makes, across intervals, offsets, fractional intervals and fixed and calendar date intervals. A fixed interval in a region zone has no span bound. Under 200 parent buckets, a histogram reserves for all 200 of its nested buckets. Each bucket of a sketch reserves the bytes above. A keyword `cardinality` under a bucket reserves its ordinals.
- AC-3: under a `composite` they are still refused by name.
- AC-4: over two shards, each bucket's sketches are merged by the coordinator. A `median_absolute_deviation` under a `terms` answers over REST.
- AC-5: over REST, `percentiles` at compression 10,000 under a `terms` whose buckets' digests do not fit the query pool gets a 429 `circuit_breaking_exception`, and the same request at the default compression is served.

## Test plan

`oss-reader`: `bucket/sketch_subs_tests.rs` (AC-1 to AC-3), and `bucket/keyed_subs_tests.rs` (AC-2's bound). `oss-node`: `coordinate.rs` `a_cardinality_and_percentiles_under_a_bucket_merge_across_the_shards` and `search_pipelines.rs` `a_median_absolute_deviation_answers_over_a_numeric_field` (AC-4), and `sketches_under_buckets_that_do_not_fit_are_refused` (AC-5).

## S3 request budget

None. The bound reads doc-values metadata already loaded at open. LIST 0, HEAD 0, PUT 0, and GETs unchanged: the sub-aggregation reads the same doc values a scalar one does.

## CPU

The engine's own per-bucket collection, as at the top level. The bound costs one pass over each segment's field metadata for each request.

## Switch

None: the request was refused before, and a request without these sub-aggregations is unchanged, except that a histogram's other sub-aggregations now reserve less (a tighter bound, never a looser one).
