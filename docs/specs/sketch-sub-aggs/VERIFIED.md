# Verified: sketch metrics under bucket aggregations

Recorded on 2026-12-03.

- AC-1: `each_bucket_answers_its_own_sketch`, `a_keyword_terms_and_a_range_hold_sketches_of_numbers_and_keywords`, `an_empty_bucket_answers_the_empty_sketch` (`crates/reader/src/aggs/bucket/sketch_subs_tests.rs`)
- AC-2: `each_bucket_reserves_its_sketch`, `the_span_bound_is_at_least_the_buckets_made`, `a_nested_histogram_reserves_for_every_parents_buckets`, `a_keyword_cardinality_under_a_bucket_reserves_its_ordinals` (`sketch_subs_tests.rs`), `a_histograms_sub_aggregations_reserve_for_the_fields_values` (`crates/reader/src/aggs/bucket/keyed_subs_tests.rs`)
- AC-3: `a_composite_still_refuses_them` (`sketch_subs_tests.rs`)
- AC-4: `a_cardinality_and_percentiles_under_a_bucket_merge_across_the_shards` (`crates/node/tests/it/coordinate.rs`), `a_median_absolute_deviation_answers_over_a_numeric_field` (`crates/node/tests/it/search_pipelines.rs`). The two shards of the coordinator test hold the same documents, which is what the test fixture provides, so a coordinator that kept only one shard's sketch would also pass it. The merge itself is the reduce the top-level metrics already use.
- AC-5: `sketches_under_buckets_that_do_not_fit_are_refused` (`search_pipelines.rs`)

Each was seen red:
- AC-1, AC-2 and AC-4 failed with the parse gate restored, which refuses these sub-aggregations.
- AC-2's sketch bytes failed with the `cardinality` reservation removed.
- AC-2's bound failed against the old values-only bound (it reserved 200 buckets, not 53). The nested test failed with a parent's bound taken as the span's alone (53 for 200 nested buckets). The span test failed with region zones allowed a bound. The ordinals test failed with only top-level aggregations walked.
- AC-5 failed with the percentiles' bucket bytes set to 0: the request was served.

Several older tests used `percentiles` as their example of an unserved sub-aggregation. They now use `rare_terms`, which is still refused.

An independent code review found four blocking points, all fixed: the nested bound, region-zone fixed intervals and day-skipping zones, the digest's size, and the ordinals of a nested keyword `cardinality`. It also asked for a limit test, which is AC-5.

Run locally: `cargo test -p oss-reader --lib` (1,443 passed) and `cargo test -p oss-node --all-features --test it` (391 passed). Not run locally: coverage and mutation, which are left to CI.
