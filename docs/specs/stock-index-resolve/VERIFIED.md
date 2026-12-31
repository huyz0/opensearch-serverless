# Verified: stock index-name resolution

2026-12-31, on the branch of its PR.

- AC-1: `every_recorded_resolution_is_the_javas` in crates/stock-cluster-state/tests/resolve.rs: all 1,173 rows (32 expression lists, 17 options, with and without data streams, and 5 lists over a state with no index) the same as 3.10.0's resolver, names or exception class and message (`cargo test -p oss-stock-cluster-state --test resolve`, 1 passed). The rows were written by crates/stock-cluster-state/tests/fixtures/resolve/ResolveRecordings.java against the 3.10.0 jars.
- AC-2: `simple_match_is_globs_star` and `missing_and_closed_follow_the_options` (date math refused by name), with `every_index_is_the_visible_ones_the_states_ask_for`, `patterns_expand_and_exclusions_after_one_take_out`, `aliases_and_data_streams_stand_for_their_indices` `a_frozen_index_is_left_out_when_throttled_ones_are_ignored` and `a_data_stream_with_no_index_in_the_state_is_no_name`, in crates/stock-cluster-state/src/resolve/tests.rs (`cargo test -p oss-stock-cluster-state --lib resolve`, 7 passed).
- AC-3: `scripts/tree-checks.sh` clean.
