# Verified: page cache file limits

Run on 2026-12-07 (Linux cloud container) with `cargo test -p oss-node --all-features` on the named tests; `scripts/tree-checks.sh` and `cargo clippy -p oss-node --all-features --all-targets -- -D warnings` clean.

- AC-1: `the_file_limits_default_to_the_engines_and_refuse_what_they_cannot_hold` in crates/node/src/boot/config/tests/resident.rs
- AC-2: `the_file_limits_reach_the_page_cache_and_default_to_the_engines` in crates/node/src/page_cache_disk.rs
- AC-3: `a_read_through_node_with_a_heap_bound_answers_as_a_demand_filled_one` in crates/node/tests/it/page_cache_limits.rs (answers equal; the tier holds files; no counter is read, see the spec's "Not here")
- AC-4 (stats): `the_page_caches_counters_are_reported_as_numbers_beside_whether_demand_paging_works` in crates/node/src/nodes_stats/page_cache_tests.rs
- AC-6: `a_heap_bound_refuses_a_whole_file_open_before_it_fetches_a_byte` in crates/node/src/page_cache_disk.rs (seen red with the bound set to 0)
- AC-5: `a_heap_bound_under_the_floor_is_named_in_a_warning` and `the_page_cache_limits_come_from_the_register_and_their_variables_are_ignored_and_named` in crates/node/src/boot/persisted_tests.rs, and `the_nodes_settings_form_a_valid_registry`

NOT-RUN: `scripts/gate.sh`, coverage, mutants; the new tests were not seen red before the code. Default-feature clippy of oss-node has dead-code errors in plugin_gates and cluster_plugin_keys that predate this change.
- AC-7: `the_inflight_bound_is_raised_to_one_request_and_held_under_the_page_cache_pool` and `the_file_limits_reach_the_page_cache_and_default_to_the_engines` in `crates/node/src/page_cache_disk.rs`. Seen failing first (the field did not exist). Not measured: latency or heap at other values.
