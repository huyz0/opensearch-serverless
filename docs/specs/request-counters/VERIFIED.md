# Request counters: verification

Run in the cloud sandbox with `cargo test -p oss-node --features reader,writer,coordinator` and `cargo test -p oss-rest`.

- AC-1: `a_booted_node_counts_its_requests_by_kind_and_times_them` (node, `tests/server/boot_usage.rs`).
- AC-2: `the_histogram_is_cumulative_with_its_sum_and_count` (node, `src/request_stats.rs`).
- AC-3: `only_a_5xx_status_is_a_failure` (node, `src/request_stats.rs`).
- AC-4: `a_duration_lands_in_the_first_bucket_that_holds_it` (node, `src/request_stats.rs`).
- AC-5: `routes_fall_into_their_kinds` (node, `src/request_stats.rs`).
- AC-6: `an_observer_sees_the_route_the_status_and_the_time` (rest, `tests/observer.rs`).
