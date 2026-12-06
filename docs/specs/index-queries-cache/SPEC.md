# Index query-cache switch

`index.queries.cache.enabled` controls Lucene's segment query cache for searches, k-NN filters, explanations, and term-vector requests. The descriptor already stores this static setting. Omitted or true uses the existing cache. False disables query-result caching on the segment cores, including background overlay lookups, while keeping sort columns, fielddata limits, and collapse caches. This does not control the object-store page cache or the separate request-result cache.

## Acceptance criteria

- AC-1: A repeated cache-eligible filter populates the default cache, while false prevents insertion and preserves the hits.

## S3 request budget

No new request type is introduced. Without the query cache, a search may re-read postings that a cached query previously skipped.

## Switch

The existing static index setting controls the behavior. Defaults stay unchanged.
