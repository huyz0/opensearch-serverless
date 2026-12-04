# Verified: parent pipeline aggregations at any depth

- AC-1: `a_cumulative_sum_in_an_inner_histogram_runs_in_every_outer_bucket` in crates/reader/src/aggs/pipeline/nested_tests.rs
- AC-2: `typed_keys_find_the_inner_aggregation_by_its_name` in crates/reader/src/aggs/pipeline/nested_tests.rs
- AC-3: `the_innermost_pipelines_run_first_and_a_missing_host_changes_nothing` in crates/reader/src/aggs/pipeline/nested_tests.rs
- AC-4: `a_parent_pipeline_below_the_top_level_parses_with_its_host_path` in crates/reader/src/aggs/pipeline/nested_tests.rs
- AC-5: `a_parent_pipeline_in_a_nested_histogram_runs_in_each_outer_bucket` in crates/node/tests/it/search_pipelines.rs
- AC-6: `a_sibling_pipeline_below_the_top_level_parses_with_its_host` in crates/reader/src/aggs/pipeline/nested_tests.rs
- AC-7: `a_sibling_pipeline_is_computed_in_every_bucket_of_its_host` in crates/reader/src/aggs/pipeline/nested_tests.rs
