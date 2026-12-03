# weighted_avg aggregation

## Serves

`weighted_avg`, a metric stock registers that this node refused. It averages a `value` field, each value counted by its document's `weight` field: a price weighted by quantity, a score weighted by votes.

## Change

lucene-rust's bucket engine gains `AggNode::WeightedAvg` (`WeightedAvgAggregator` at 3.10.0): a second leaf reads the weight column beside the value's, and each owning bucket keeps a compensated weighted sum and a compensated weight sum. A document without a value is skipped. A document without a weight takes the weight's `missing`, or is skipped. A document with several weights fails the pass with stock's message.

`oss-reader` reads the body as `MultiValuesSourceParseHelper` declares it:

- `value` and `weight`, each a `field_config` object of `field` and `missing`.
- `format`, `value_type` and a field config's `script` are refused as not supported by this node yet.
- A missing `value` or `weight` is refused with the message stock fails its first segment with.

A field resolves as `ValuesSourceConfig.resolveUnregistered` resolves it. Any numeric or date field reads its values as numbers, and a date is shown raw, as stock's `RAW` format shows it. An unmapped field reads nothing. A keyword, geo_point or other field is refused, and a text field fails as fielddata. `missing` takes the column's encoding as on the other numeric metrics ([metric-missing](../metric-missing/SPEC.md)).

The result is `(sum, weight)`. Shards reduce as `InternalWeightedAvg.reduce` does, compensated sums of the weights and the sums. The response writes `value` as `sum / weight`, and `null` when the weight is 0. The typed key is `weighted_avg#name`. An order by the sub-aggregation sorts by `sum / weight`.

It is served at the top level and under the bucket aggregations that hold scalar metrics, but not under a `composite`. A forwarded shard search ([forwarded-aggregations](../forwarded-aggregations/SPEC.md)) does not carry it. A pipeline's `buckets_path` to it stays refused.

## Acceptance criteria

- AC-1: a double value weighted by a long field gives the sum of each value times its document's weight, and the sum of the weights. Each value of a multi-valued field counts its document's weight once.
- AC-2: a weight's or a value's `missing` stands in for a document without one. A field no mapping names reads nothing. A `missing` the column cannot encode exactly is refused.
- AC-3: a document with two weights fails the shard with 500 `aggregation_execution_exception` and stock's message. A keyword weight field is refused with 400.
- AC-4: shards reduce to compensated sums. The response writes `sum / weight`, and `null` with no weight. The typed key is `weighted_avg#name`.
- AC-5: under a `histogram`, each bucket holds the weighted average of its own documents.
- AC-6: the body is parsed as stock parses it: unknown keys, a non-object `value`, an unknown field config key, a config without `field`, and a missing `weight` are refused with stock's messages, and `format` and `script` as not supported.
- AC-7: over a REST search across two shards, the aggregation answers the reduced value at the top level and under a keyword `terms`.

## Test plan

lucene-rust: `bucket_aggs` unit tests and `a_weighted_avg_over_an_index_matches_a_scan_of_both_fields`. `oss-reader` unit tests in `metric/weighted_tests.rs` (AC-1 to AC-6). The node integration test `a_weighted_avg_reduces_over_two_shards` (AC-7).

## S3 request budget

None. The weight's doc values are a second column of the same segment blobs a metric already reads. LIST 0, HEAD 0, PUT 0, and GETs unchanged.

## Memory and CPU

- **Memory:** an owning bucket holds four doubles (32 bytes), within what a scalar metric's state reserves for each bucket. A segment holds one more open column.
- **CPU:** one more column read for each document with a value, and a multiply and two compensated adds for each value. That is about twice an `avg` of the same field.

## Switch

None: it was refused before, and a request without it is unchanged.

## Risks

No fixture was recorded from Java. The arithmetic is `CompensatedSum` in the order stock adds, and the tests hold it to exact sums over integer weights.
