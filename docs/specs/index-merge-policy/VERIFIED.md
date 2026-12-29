# Verified: an index's own merge policy

Tests run in the cloud sandbox.

- AC-1: `each_key_takes_what_stock_takes`, `a_value_stock_refuses_is_refused_with_stocks_message` and `the_three_read_keys_make_the_policy_and_the_rest_change_nothing` in crates/node/src/writer/merging/policy/tests.rs; `an_indexs_merge_policy_is_read_flat_or_nested` in crates/node/src/descriptor_routes_tests.rs; `an_indexs_policy_takes_the_nodes_place_within_the_node_settings_bounds` in crates/node/src/writer/merging.rs; `sizes_are_read_as_stock_reads_them` in crates/node/src/writer/merging/policy/byte_size.rs; `an_indexs_merge_policy_takes_the_nodes_place_and_an_update_reaches_the_open_shard` in crates/node/tests/it/writer_merge_index_policy.rs; `merging_costs_no_more_requests_than_not_merging` in crates/node/tests/it/writer_merge_budget.rs.
