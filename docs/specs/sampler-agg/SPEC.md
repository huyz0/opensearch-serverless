# sampler aggregation

## Serves

The `sampler` aggregation, which was refused as not supported: sub-aggregations over the shard's best-scoring documents only, as a "significant terms of the top matches" panel or client asks.

## Change

`SamplerAggregationBuilder`, `SamplerAggregator` and `BestDocsDeferringCollector` at OpenSearch 3.10.0:

- The body takes `shard_size` (default 100). Any other key, or a value that is not a number, is refused with stock's `Unsupported property "x" for aggregation "name` (its missing quote included). A `shard_size` below 1 is refused with `TopScoreDocCollectorManager`'s message when the request is read.
- On each shard the top `shard_size` documents of the query by score are found first, ties going to the lower document as `TopScoreDocCollector` breaks them. The aggregation is then a `filter` whose query matches exactly those documents with their scores, so its count is the sample's size and its sub-aggregations see only the sample. The result writes as a `filter` does, typed `sampler`.
- A `sampler` beneath another aggregation, which stock samples once a parent bucket, is refused as not supported yet. `diversified_sampler` is not ported.

## Acceptance criteria

- AC-1: the body takes `shard_size`, defaults it to 100, and refuses other keys and a size below 1 with stock's messages.
- AC-2: the sub-aggregations of a `sampler` see only the top `shard_size` documents by score, ties to the lower document, and a sample larger than the matches holds them all.
- AC-3: a `sampler` beneath another aggregation is refused as not supported.

## Test plan

`crates/reader/src/aggs/bucket/sampler_tests.rs`, on a real index of four segments.

## S3 request budget

None: the sample is scored over segments the search already opens. LIST 0, HEAD 0, PUT 0, GET 0 beyond the search's own.

## Memory and CPU

One scoring pass of the query a `sampler`, with a top-documents queue of at most `min(shard_size, max_doc)` entries (12 bytes each, as stock's breaker counts them), grown as matches arrive; then the filter walks the sampled documents only. Stock scores once and replays; this scores the query once more, so a `sampler` costs one extra pass over the query's matches.

## Switch

None: the aggregation was refused before.

## Risks

A `sampler` under a bucket aggregation stays refused until the per-bucket sample is ported.
