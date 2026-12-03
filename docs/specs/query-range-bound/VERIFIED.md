# Verified: a query's range bounds a histogram's buckets

Recorded on 2026-12-03.

- AC-1: `a_required_range_bounds_the_field` (`crates/reader/src/aggs/bucket/query_ranges_tests.rs`)
- AC-2: `a_date_range_reads_its_date_math_at_the_searchs_instant` (`query_ranges_tests.rs`)
- AC-3: `a_histogram_reserves_for_the_buckets_the_query_lets_match` and `the_bound_under_a_query_is_at_least_the_buckets_made` (`query_ranges_tests.rs`). The second counts the buckets in the written answer, including over the multi-valued mv field that `oss-testkit` now writes (`Spec::with_multi_values`).
- AC-4: `a_global_aggregation_ignores_the_query` (`query_ranges_tests.rs`)

Each was seen red:
- AC-3 failed with `span_buckets` reading no query range (257 buckets, not 11). The bucket-count test failed with the single-valued check removed (11 reserved for 210 buckets made over the multi-valued field).
- AC-4 failed with a `global` passing the query's ranges on.
- AC-2's last case reads the system clock without the `now` check, so it gives a bound where `None` is expected.

An independent code review found two blocking points, both fixed: a multi-valued field was undercounted, and no test compared the bound with the buckets made under a query. Its minor point, sharing one bounds function with `lucene_range::date_range`, is left as is, because both call the same `date_math` functions at the same instant.

Run locally: `cargo test -p oss-reader --lib`, `cargo test -p oss-node --all-features --test it`, and `cargo clippy` on both crates. Not run locally: coverage and mutation, which are left to CI.
