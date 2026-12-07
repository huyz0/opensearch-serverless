# 0174: Metric and histogram aggregations split their segments across idle cores, behind the same setting, default off

**Status:** Accepted after three independent reviews (two split, one tie-break), 2026-12-07.

## Context

[ADR 0173](0173-a-long-search-hands-its-segments-to-idle-cores-behind-a-setting.md) slices top-hits and field-sorted searches. Aggregations stay on one thread: `aggregate_tree` in lucene-aggs can run slices concurrently but returns one result per slice, and nothing merges them.

## Decision

1. lucene-aggs gains `reduce` (merge per-slice results in slice order) and `is_reducible` (a recursive allow-list: Metric, Histogram, DateHistogram, Fixed, with sub-aggregations of the same kinds). Terms, numeric terms, cardinality, percentiles, top hits, nested, composite and every other node keep the tree sequential: per-slice `shard_size` truncation and sketches do not merge exactly.
2. Histogram buckets merge by key, counts add, sub-aggregation owners are remapped per slice; `min_doc_count`, bounds and gap filling run after the merge; the bucket limit is checked again on the merged result.
3. The split is decided up front, not by elapsed time: `serverless.search.segment_slices` (default 1 = off) gives k; the tree must be reducible, the documents to scan (segments answered from points counts excluded) well above 4096, and the partition is contiguous with at least two segments per slice. Same k and same data give the same bytes.
4. Float sums are merged in slice order and may differ in the last bit from the sequential sum (the compensated sum is order dependent); counts, min and max are exact. Concurrent Lucene reorders sums too. The segment cache's exactness guard is unchanged.
5. Memory for k states is reserved before the split and released on error.

## Review

Reviewer 1: leave aggregations alone, a narrow time-based escalation later. Reviewer 2: restricted up-front plan. Tie-break: build the restricted up-front plan; chunked re-runs of `aggregate_tree` repeat planning and make cost and bytes timing dependent; accept reordered float sums, deterministic for a fixed k. Majority adopted. A time-based variant needs its own ADR.

## Before the default changes from 1

The criteria of ADR 0173, measured on aggregation workloads, plus the spread of float sums against the sequential run.
