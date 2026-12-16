# Verified: slice of a scroll or a point in time

Run on 2026-12-09 in a Linux sandbox: `cargo test -p oss-reader --lib slice_tests` (5 passed), `cargo test -p oss-node --features writer,coordinator,reader --test it -- scroll` (11 passed).

- AC-1: `slices_of_the_id_partition_the_documents`, `slices_of_a_number_field_partition_the_documents` in crates/reader/src/dsl/slice_tests.rs
- AC-2: `a_slice_narrows_the_query_it_is_given` in crates/reader/src/dsl/slice_tests.rs
- AC-3: `a_bad_slice_fails_as_stock_does`, `the_field_checks_are_stocks` in crates/reader/src/dsl/slice_tests.rs
- AC-4: `the_slices_of_a_scroll_split_the_documents_whatever_the_shard` in crates/node/tests/it/scroll_slice.rs
- AC-5: `a_slice_is_for_a_scroll_or_a_point_in_time_and_no_more_than_the_limit` in crates/node/tests/it/scroll_slice.rs
