# Pipeline aggregations at any depth

## Serves

Stock-client compatibility sweep, gap AG-09 (high impact). Dashboards' cumulative sum, derivative, moving average and serial diff with a split series build `terms > date_histogram > cumulative_sum`, and its average, sum, min and max bucket metrics with a split build a sibling pipeline in the buckets of the split (AG-08); here a parent pipeline was served only directly under a top-level aggregation, a sibling only at the top level, and a deeper one was refused 400 "a [x] aggregation under another aggregation".

## Change

A parent pipeline (`derivative`, `cumulative_sum`, `serial_diff`, `bucket_sort`, `bucket_script`, `bucket_selector`, `moving_fn`) is accepted inside any bucket aggregation that holds sub-aggregations, at any depth up to the existing nesting limit. It is validated against its host exactly as at the top level. Its `host` is the path of names from the top-level aggregation to the host joined by `>` (names cannot contain `>`), and the pipeline list the search carries is unchanged in shape, so the forwarded wire, the shard and the shard reduce are untouched.

After a top-level aggregation renders, the pipelines beneath it run over the rendered body, the innermost host first (each aggregation reduces before the one holding it), in every bucket of the aggregations above: the body is read back, the host found in each outer bucket by its name (`type#name` under `typed_keys`), the pipelines applied to that host's buckets, and the body written again. The top-level host's own parent pipelines then run as before.

- A sibling pipeline (`avg_bucket`, `sum_bucket`, `min_bucket`, `max_bucket`, `stats_bucket`, `extended_stats_bucket`, `percentiles_bucket`) inside a bucket aggregation at any depth is checked against the aggregations beside it, as at the top level, and its result is written in every bucket of the aggregation that holds it, after the bucket's sub-aggregations, computed over the sub-aggregation of that bucket its path names. In a host, siblings run before the host's own parent pipelines, as a reduce computes a bucket's pipelines before the aggregation's.
- **Differs (scalable subset):** a pipeline whose input is a `composite` or another aggregation the top level does not serve is still refused 400 "not supported by this node yet", and a `meta` on a nested pipeline is refused.
- A host that is not found in a bucket (a path that matches nothing) leaves that bucket unchanged.

## Acceptance criteria

- AC-1: a `cumulative_sum` in a histogram nested in another bucket aggregation accumulates inside each outer bucket on its own.
- AC-2: under `typed_keys` the inner aggregation is found by its name and the result is written as `simple_value#name`.
- AC-3: with pipelines at two depths the innermost runs first; a host path that matches nothing changes nothing.
- AC-4: the request parses with the pipeline's host as `outer>inner`.
- AC-6: a sibling pipeline in a bucket parses with the host that holds it and fails validation, as at the top level, for a path naming nothing beside it.
- AC-7: a sibling pipeline's result is written in every bucket of its host, under `typed_keys` as `type#name`.
- AC-5: over a REST search the nested pipeline's result is written in every outer bucket, with and without `typed_keys`, and a nested sibling pipeline likewise (`a_sibling_pipeline_in_a_bucket_is_written_in_each_bucket`).

## Test plan

`crates/reader/src/aggs/pipeline/nested_tests.rs` (AC-1 to AC-4, AC-6, AC-7), `crates/node/tests/it/search_pipelines.rs` (AC-5).

## S3 request budget

Zero: the pass reads the response of the aggregation, not the index. LIST 0, HEAD 0, PUT 0.

## Memory and CPU

The rendered body of a top-level aggregation that holds nested pipelines is read back whole and written again, as a top-level host's already is (the parse refuses more than 8 MiB, the 65,535-bucket limit bounds it). One parse and one write a request that uses the feature; none otherwise.

## Switch

None: a request with a nested parent pipeline was refused before, and one without is unchanged.
