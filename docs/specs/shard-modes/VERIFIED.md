# Shard modes: verified

- AC-1: `a_moded_index_routes_every_recorded_id_to_the_javas_unit_and_lists_live_units`, `an_index_without_a_mode_routes_as_core_over_every_shard`, `a_routing_from_a_layout_equals_one_from_its_bytes` in `crates/cluster/tests/it/routing/index_routing.rs`.
- AC-2: `a_create_takes_the_javas_modes_and_refuses_anything_else`, `an_adaptive_index_is_one_unit_whatever_it_declares` in `crates/node/tests/it/shard_modes.rs`.
- AC-3: `a_fixed_index_puts_and_finds_every_document_in_the_unit_its_layout_names` in `crates/node/tests/it/shard_modes.rs`. Seen red before the fix: the descriptor routes built every index's `IndexInfo` without its layout, and 151 of 230 hits sat in core's shard.
- AC-4: `a_search_and_a_count_visit_the_live_units_and_never_the_retired_one`, `a_routed_search_visits_the_unit_its_value_hashes_to` in `crates/node/tests/it/shard_mode_fanout.rs`.
- AC-5: `a_layout_routes_and_lists_its_live_units_only` in `crates/writer/src/bulk/run.rs`, `live_of_lists_a_layouts_live_units_or_every_shard` in `crates/cluster/tests/it/routing/index_routing.rs`.
