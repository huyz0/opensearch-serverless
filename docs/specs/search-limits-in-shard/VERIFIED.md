# Verified: search limits inside a shard

- AC-1: `a_shard_without_limits_counts_every_document` in crates/reader/src/stop_shard_tests.rs, and `a_shard_guard_carries_the_check_window_and_leaves_no_scope_behind` in crates/reader/src/stop_tests.rs
- AC-2: `a_spent_timeout_cuts_the_collection_inside_the_shard` in crates/reader/src/stop_shard_tests.rs (seen red with enter_shard returning None)
- AC-3: `a_cancel_inside_the_shard_stops_it_with_an_error` in crates/reader/src/stop_shard_tests.rs (seen red with enter_shard returning None)
- AC-4: `a_spent_cancel_interval_stops_the_shard_with_an_error` in crates/reader/src/stop_shard_tests.rs
- AC-5: `a_cancel_racing_the_entry_of_a_shard_reaches_its_scope` in crates/reader/src/stop_tests.rs (200 races); the time to end is `time_from_a_cancel_to_the_shards_ending` in crates/reader/tests/it/search_stop_bench.rs
- AC-6: `a_body_timeout_marks_a_slow_search_of_one_shard_timed_out` and `a_body_timeout_marks_a_slow_search_over_two_shards_timed_out` in crates/node/tests/it/search_limits.rs
- AC-7: `the_check_interval_is_a_dynamic_node_setting_from_zero_to_a_million` in crates/node/src/search_stop.rs and `a_shard_guard_carries_the_check_window_and_leaves_no_scope_behind` in crates/reader/src/stop_tests.rs
- AC-8: `a_search_already_cancelled_enters_a_cancelled_scope` in crates/reader/src/stop_tests.rs
- AC-9: NOT-RUN: the tests live in lucene-rust and ran there before its PR 791 merged (a_cancelled_request_stops_a_segment_at_its_next_window, a_passed_cancel_time_cancels_at_the_next_checkpoint, a_searchs_walk_stops_when_its_request_is_cancelled_but_a_build_does_not, a_pass_cut_short_by_a_cancel_or_a_deadline_caches_nothing seen red with the old check, exact_search_ends_when_its_request_is_cancelled); this repo is pinned to the merge commit
- AC-10: `per_document_cost_of_the_checks` and `time_from_a_cancel_to_the_shards_ending` in crates/reader/tests/it/search_stop_bench.rs, run with `--release -- --ignored --nocapture`; the numbers are in the spec
