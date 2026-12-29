# Verified: split fences

- AC-1: `a_search_reads_the_live_units_from_the_descriptor_once_unit_0_is_retired_and_gone` in crates/node/tests/it/shard_modes.rs; fails (the search keeps reading unit 0's layout and gets no answer from the halves) when the node does not install the layout source.
- AC-2: `a_node_opening_a_unit_whose_split_is_pending_drops_the_split_first` in crates/node/tests/it/shard_modes.rs.
- AC-3: `live_units_and_a_pending_splits_halves_open_and_a_retired_unit_does_not` and `the_fence_refuses_a_retired_unit_and_passes_a_half_and_an_index_without_a_mode` in crates/node/src/writer/split/mod.rs.
- AC-4: `settling_drops_a_pending_split_of_the_unit_with_one_get_and_one_put`, `settling_a_unit_with_nothing_pending_reads_once_and_an_index_without_a_mode_reads_nothing` and `a_split_applied_while_the_head_was_claimed_refuses_the_open` in crates/node/src/writer/split/mod.rs.
- AC-5: `a_search_reads_the_live_units_from_the_descriptor_once_unit_0_is_retired_and_gone` in crates/node/tests/it/shard_modes.rs, the read count over 20 searches from the emulator's meter.
