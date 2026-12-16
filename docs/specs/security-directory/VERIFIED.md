# Security directory sets: verified

Slice 1, run 2026-12-07 in a Linux sandbox: `cargo test -p oss-meta --test descriptors directory`, `cargo test -p oss-format --lib directory`, `cargo clippy -p oss-meta -p oss-format --all-targets -- -D warnings`. The tests were written with the code and not seen failing first.

- AC-1: `a_set_below_the_cap_stays_flat_and_the_1001st_name_moves_it`, `another_node_finds_a_moved_set_through_the_flat_marker`
- AC-2: `a_lookup_costs_two_requests_cold_one_for_a_missing_name_and_none_warm`
- AC-3: `a_change_drops_only_the_changed_shard_from_another_nodes_cache`, `a_node_too_far_behind_drops_everything`, `a_delete_of_an_absent_name_still_moves_the_root`
- AC-4: `a_writer_that_died_before_the_root_is_caught_by_the_max_age`
- AC-5: `a_full_shard_refuses_a_new_name_and_still_takes_a_replace`
- AC-6: `pages_cover_every_name_once_by_whole_shards`
- AC-7: `a_root_round_trips_with_its_log`, `the_log_names_what_changed_and_forgets_the_old`, `a_shard_is_stable_and_spread`, `a_malformed_root_is_refused`, `keys_sit_beside_the_flat_marker`

Slice 2, run 2026-12-07 in a Linux sandbox: `cargo test -p oss-node --all-features --test server security_directory`. The tests were written with the code and not seen failing first, except that the paged list was first refused 400 for the undeclared `size` and `from` parameters, which the test caught.

- AC-8: `the_1001st_user_moves_the_set_and_every_route_still_answers`
- AC-9: `a_moved_list_needs_a_page_and_pages_cover_every_user_once`
- AC-10: `the_node_looks_a_moved_users_up_by_name_and_bounds_cold_lookups`, `the_bucket_allows_a_burst_then_the_refill_rate`

Slice 3, run 2026-12-07 in a Linux sandbox: `cargo test -p oss-node --all-features --test server security_directory`. Written with the code, not seen failing first.

- AC-11: `the_1001st_tenant_moves_the_set_and_lists_by_page`
- AC-12: `a_requested_tenant_is_checked_by_name_in_a_moved_set`
