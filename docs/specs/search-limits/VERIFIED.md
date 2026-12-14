# Verified: search time limits

- AC-1: `a_body_timeout_sets_the_limit_in_milliseconds` in crates/reader/src/dsl/source_tests.rs
- AC-2: `the_url_timeout_replaces_the_bodys` in crates/reader/src/dsl/url_params.rs
- AC-3: `a_spent_timeout_leaves_out_the_shards_after_the_first_and_says_timed_out` in crates/node/tests/it/search_limits.rs
- AC-4: `a_timeout_not_yet_spent_changes_nothing` in crates/node/tests/it/search_limits.rs
- AC-5: `a_search_cancelled_after_every_shard_answered_fails_whole` (seen red with the post-check removed), `a_cancelled_search_fails_whole` and `a_search_cancelled_after_its_time_fails_whole` in crates/node/tests/it/search_limits.rs
- AC-6: `the_time_limits_are_read_from_the_start`, `zero_is_no_limit` and `the_installed_control_is_this_threads_until_dropped` in crates/node/src/search_stop_tests.rs
- AC-7: `the_nodes_settings_form_a_valid_registry` in crates/node (registry check over every provider)
- AC-8: `the_url_cancel_interval_cancels_a_search_over_two_shards_and_over_one` in crates/node/tests/it/search_limits.rs and `the_url_interval_replaces_the_default_and_a_request_cannot_lift_it` in crates/node/src/search_stop_tests.rs
