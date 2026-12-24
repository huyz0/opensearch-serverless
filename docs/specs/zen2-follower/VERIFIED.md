# Zen2 follower: verified

Slice C, 2026-12-24, on the branch of its PR. `cargo test -p oss-stock-coordination`: 45 passed (10 unit, 35 in the `it` binary: 9 follower, 5 contract, 13 simulation, 8 wire).

- AC-1: `join_messages_match_the_java`, `peers_messages_match_the_java`, `publication_answers_and_checks_match_the_java`, `rejections_are_the_java_exceptions` in crates/stock-coordination/tests/it/wire.rs.
- AC-2: `a_java_publication_inflates_to_the_states_own_bytes`, `a_rust_publication_reads_back_and_its_size_is_bounded`, `truncated_or_damaged_messages_are_errors_never_panics`.
- AC-3: `the_follower_joins_the_manager_and_applies_its_state`, `every_publication_is_applied_once_in_order` in crates/stock-coordination/tests/it/sim/mod.rs.
- AC-4: `a_manager_failover_moves_the_follower_to_the_new_term`, `a_new_manager_not_publishing_to_the_follower_is_found_and_joined`.
- AC-5: `a_partition_removes_the_follower_and_healing_lets_it_rejoin`.
- AC-6: `a_stale_term_or_version_publication_is_refused`.
- AC-7: `fault_detection_follows_the_stock_settings`, `a_dropped_connection_fails_the_manager_at_once`, `a_refused_check_fails_the_manager_at_the_next_check`, `leader_check_failures_follow_their_kind`.
- AC-8: `a_state_the_follower_cannot_read_refuses_the_join_by_name`, `a_diff_without_its_base_is_refused_and_the_full_state_follows`.
- AC-9: `a_seed_replays_the_same_trace`.
- AC-10: `stock_defaults_hold_without_settings`, `every_key_is_read_with_its_units`, `time_values_parse_as_the_java_does`, `values_outside_the_java_bounds_are_refused` in crates/stock-coordination/src/settings.rs.
- AC-11: `a_commit_keeps_its_state_while_a_later_publication_is_accepted`, `a_dropped_connection_fails_the_calls_to_that_node`, `following_a_manager_releases_the_probed_connections`, `the_first_publication_of_a_term_runs_the_join_validators`, `a_state_past_the_hosts_limit_is_refused` in crates/stock-coordination/tests/it/contract.rs.
