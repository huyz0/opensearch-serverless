# Stock cluster state codec: verified

Skeleton and codec, 2026-12-24.

- AC-1: `every_type_writes_back_to_its_bytes`, `unknown_tags_deep_nesting_and_non_maps_are_refused`, `settings_round_trip_every_value_kind`, `a_map_diff_round_trips_and_applies_in_java_order`, `a_complete_diff_carries_the_value_or_keeps_the_old_one`, `values_have_the_bytes_java_writes`, `a_map_diff_has_the_bytes_java_writes`, `hash_maps_and_sets_compare_without_order`.
- AC-2: `the_stub_refuses_every_custom_by_name`, `a_registered_custom_round_trips_by_name`, `a_second_codec_for_a_name_is_refused`, `a_codec_that_builds_another_name_is_refused`, `a_complete_custom_diff_carries_the_value_or_keeps_the_old_one`.
- AC-3: `only_the_shell_version_is_spoken`.
- AC-4: `every_recorded_state_writes_back_byte_for_byte` over the 16 states in `crates/stock-cluster-state/tests/fixtures/3.10.0/single-node/`: the empty cluster, two indices with replicas, a mapping update, an alias, a template, a closed index, an index block and a deleted index; and the 52 states in `crates/stock-cluster-state/tests/fixtures/3.10.0/three-nodes/`, from three nodes: started and relocating replicas, a rollover, a shard failed for good with its exception chain, a node leaving. `three_node_states_hold_what_the_steps_made` checks those values.
- AC-5: `every_recorded_diff_writes_back_and_makes_the_next_state` (over both sets, every diff whose base state is recorded applied: 65 of 67), `a_diff_applies_only_to_the_state_it_was_made_from`.
- AC-6: `truncations_are_errors`, `single_byte_corruptions_decode_or_err` and `trailing_bytes_are_refused` on every run; `every_truncation_is_an_error` and `every_single_byte_corruption_decodes_or_errs` (masks 0xFF, 0x80 and 0x01 at every byte of every fixture) ignored as slow, run by hand on 2026-12-24: pass.
- AC-7: `scripts/check-port-map.py` prints `check-port-map: ok`.
- AC-8: `room_reserved_up_front_is_capped`, `nesting_at_the_limit_is_read_and_a_huge_count_reserves_little`, `keys_have_the_bytes_java_writes`.
- AC-9: `a_diff_shares_the_indices_it_leaves_alone` over every applied diff of both recorded sets, run 2026-12-29: pass (some indices shared, some copied).
- AC-10: `a_diff_made_from_two_states_is_the_one_java_wrote`, `every_recorded_custom_round_trips_and_its_diffs_apply`, `a_made_diff_is_the_javas_for_every_shape`, `a_whole_custom_diffs_as_the_custom_after`, `a_made_diff_carries_each_part_in_its_own_form_and_applies`, `a_state_diff_with_a_custom_no_codec_reads_is_refused` pass, run 2026-12-29: 65 recorded state diffs made again, every one Java's bytes (one, three-nodes diff-2-3, after taking Java's rebuilt blocks); mutants in the diff writer: none missed.
