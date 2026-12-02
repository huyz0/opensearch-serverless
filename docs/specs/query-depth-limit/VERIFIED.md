# Verified: query depth limit

- AC-1: `the_deepest_query_allowed_runs_on_a_two_mebibyte_stack` in crates/reader/src/dsl/query_depth_tests.rs
- AC-2: `a_held_query_counts_toward_the_query_depth_limit` in crates/reader/src/dsl/queries/wrapper_tests.rs
- AC-3: `deep_aggregations_are_refused_without_overflowing_the_stack` in crates/reader/src/dsl/query_depth_tests.rs
