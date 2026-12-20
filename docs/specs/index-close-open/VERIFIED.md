# Verified: ISM close and open as read and write blocks

- AC-1: `a_held_shard_answers_403_once_the_interval_passes_and_opens_again_when_lifted` in crates/node/tests/it/read_block_recheck.rs
- AC-2: `within_the_interval_a_held_shard_still_answers_and_asks_for_nothing` in crates/node/tests/it/read_block_recheck.rs
- AC-3: `an_interval_of_zero_keeps_the_old_behaviour` in crates/node/tests/it/read_block_recheck.rs
- AC-4: `an_unblocked_held_shard_costs_one_descriptor_get_an_interval` in crates/node/tests/it/read_block_recheck.rs
- AC-5: `a_get_or_multi_get_of_a_read_blocked_index_is_forbidden_per_document` in crates/node/tests/server/get_route/read_block.rs
- AC-6: `close_and_open_set_and_lift_the_blocks_and_a_backend_without_them_fails_the_step` in crates/node/src/ism_run/action_tests.rs and `closing_sets_both_blocks_in_one_write_and_opening_lifts_both` in crates/node/tests/server/settings_route/runner.rs
- AC-7: `close_and_open_follow_their_own_switch_and_take_no_keys` in crates/node/src/ism_route/noop.rs
