# Verified: page cache file limits

Run on 2026-12-07 (Linux cloud container) with `cargo test -p oss-node --all-features` on the named tests; `scripts/tree-checks.sh` and `cargo clippy -p oss-node --all-features --all-targets -- -D warnings` clean.

- AC-1: `the_file_limits_default_to_the_engines_and_refuse_what_they_cannot_hold` in crates/node/src/boot/config/tests/resident.rs
- AC-2: `the_file_limits_reach_the_page_cache_and_default_to_the_engines` in crates/node/src/page_cache_disk.rs
- AC-3: `a_read_through_node_with_a_heap_bound_answers_as_a_demand_filled_one` in crates/node/tests/page_cache_limits.rs (answers equal; the tier holds files; no counter is read, see the spec's "Not here")
- AC-4: `the_page_cache_limits_come_from_the_register_and_their_variables_are_ignored_and_named` in crates/node/src/boot/persisted_tests.rs, and `the_nodes_settings_form_a_valid_registry`

NOT-RUN: `scripts/gate.sh`, coverage, mutants; the new tests were not seen red before the code. Default-feature clippy of oss-node has dead-code errors in plugin_gates and cluster_plugin_keys that predate this change.
