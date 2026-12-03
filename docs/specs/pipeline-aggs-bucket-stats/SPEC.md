# percentiles_bucket and extended_stats_bucket pipeline aggregations

## Serves

The two sibling pipeline aggregations stock registers that this node refused: `percentiles_bucket` and `extended_stats_bucket`. Dashboards use them to show the spread of a per-bucket metric, such as the 95th percentile of daily counts. They read the same buckets `stats_bucket` reads ([pipeline-aggs-sibling](../pipeline-aggs-sibling/SPEC.md)) and run in the same pass over the rendered body after the final reduce.

## Change

`oss-reader` parses both as `BucketMetricsParser` does, with each one's own keys:

- `percentiles_bucket`: `percents` (an array of numbers, or numeric strings, as `parser.doubleValue()` reads them; default `[1, 5, 25, 50, 75, 95, 99]`) and `keyed` (a boolean, default `true`). A percent outside 0 to 100 is refused with stock's message, `percents must only contain non-null doubles from 0.0-100.0 inclusive`.
- `extended_stats_bucket`: `sigma` (a number, default 2). A negative one is refused with `sigma must be a non-negative double`.

A key of the other kind, or of the wrong token, is stock's `Unexpected token` failure.

`percentiles_bucket` sorts the values it reads and takes, for each percent `p`, the value at `Math.round(p / 100 * (n - 1))` (`PercentilesBucketPipelineAggregator.buildAggregation`). It writes them under `values`, as an object keyed by the percent's Java text when `keyed`, and otherwise as a list of `{"key", "value"}`. With no values, each one is `null`.

`extended_stats_bucket` writes `InternalExtendedStats`' body from the count, sum, min, max and sum of squares of the values. This is the same writer the `extended_stats` metric uses, so a variance over one value is `"NaN"`, as stock writes it.

With `typed_keys`, the results are `percentiles_bucket#name` and `extended_stats_bucket#name`.

Not changed: a forwarded shard search ([forwarded-pipeline-aggs](../forwarded-pipeline-aggs/SPEC.md)) still refuses both builders by name. `format` stays refused as for every sibling pipeline.

## Acceptance criteria

- AC-1: each kind over the recorder's `terms` gives the bytes Java wrote, for both paths (`a`, `_count`) and both gap policies (`fixtures/pipeline-aggs/java-bucket-stats-3.3.0.txt`).
- AC-2: `percentiles_bucket` with chosen percents, keyed and not, with no percents, and over no buckets, keyed and not, gives the recorded bytes.
- AC-3: `extended_stats_bucket` with `sigma` 0 and 3.5, over no buckets and over one bucket gives the recorded bytes.
- AC-4: the parser reads `percents`, `keyed` and `sigma`, and keeps the defaults when they are absent. It refuses a percent outside 0 to 100 and a negative `sigma` with the messages Java's builder throws (recorded under `fail.*`), and refuses a key of the other kind.
- AC-5: over a REST search each answers beside the `terms` it reads, typed or not, and a percent of 101 is a 400.

## Test plan

`oss-reader` unit tests in `pipeline/bucket_stats_tests.rs` (AC-1 to AC-4), and the node integration test `percentiles_and_extended_stats_buckets_are_written_beside_the_terms` (AC-5).

## S3 request budget

None: a pass over a rendered body. LIST 0, HEAD 0, PUT 0, GET 0.

## Memory and CPU

The values one pipeline reads are already held for `stats_bucket` (one `f64` per bucket, at most the 65,535-bucket limit). `percentiles_bucket` sorts them once, O(n log n) over at most 65,535 values. The percents are bounded by the request body.

## Switch

None: both were refused before, and a request without them is unchanged.

## Risks

The fixture is recorded against the 3.3.0 distribution's jars. The four classes these results come from read the same at 3.10.0: `PercentilesBucketPipelineAggregator`, `InternalPercentilesBucket`, `ExtendedStatsBucketPipelineAggregator` and `InternalExtendedStats`.
