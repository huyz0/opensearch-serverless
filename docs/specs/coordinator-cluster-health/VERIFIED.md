# Verified: the coordinator judges cluster health from what the shard heads say

- AC-1: `node_conditions_parse_and_compare` in crates/coordinator/tests/it/cluster_health.rs
- AC-2: `refusals_come_in_the_shells_order_and_words` and `values_stock_rejects_are_named_in_its_words` in crates/coordinator/tests/it/cluster_health.rs, and `what_cannot_be_counted_is_501_and_what_stock_rejects_is_400` in crates/node/tests/cluster_routes/waits.rs
- AC-3: `unreadable_things_are_red_and_a_missing_index_ends_it` in crates/coordinator/tests/it/cluster_health.rs
- AC-4: `shards_are_owned_dormant_or_unservable` in crates/coordinator/tests/it/cluster_health.rs
- AC-5: `counts_add_up_and_per_shard_states_are_optional` in crates/coordinator/tests/it/cluster_health.rs
- AC-6: `a_wait_is_satisfied_by_green_enough_nodes_or_a_missing_index` in crates/coordinator/tests/it/cluster_health.rs; the wait for yellow over a yellow status: `unscoped_health_is_yellow_with_the_writers_short_shards_unassigned` in crates/coordinator/tests/it/cluster_health_short.rs
- AC-3 (the words): `a_status_is_reported_as_its_word` in crates/coordinator/tests/it/cluster_health.rs
- AC-7: `a_wait_is_satisfied_by_green_enough_nodes_or_a_missing_index` in crates/coordinator/tests/it/cluster_health.rs, and `a_count_of_active_shards_is_met_by_the_figure_the_answer_shows` and `what_cannot_be_counted_is_501_and_what_stock_rejects_is_400` in crates/node/tests/cluster_routes/waits.rs.
