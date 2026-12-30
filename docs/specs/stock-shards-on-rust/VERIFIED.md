# Verified: stock shards on a Rust node, primaries

Evidence for [SPEC.md](SPEC.md), each line a test run on the branch.

- AC-1: `crates/node/src/stock/placement/tests.rs` `a_member_holding_stock_shards_announces_the_sentinel_and_the_data_role`, `stock_shards_is_true_or_false` (the rebalance refusal it named was later dropped: see `docs/specs/stock-shards-rebalance/SPEC.md`); `crates/node/src/stock/config_tests.rs` `a_member_holding_stock_shards_keeps_them_under_its_local_copy_directory` (refused without the directory and with ebs).
- AC-2: `crates/node/src/stock/stock_shards/tests.rs` `a_new_primary_takes_writes_and_reads_them_back`, `a_new_field_waits_for_the_cluster_mapping`.
- AC-3: `crates/node/src/stock/stock_shards/tests.rs` `a_closed_primary_reopens_from_its_own_files`, `a_primary_dropped_without_a_flush_replays_its_translog`, `an_empty_store_recovery_starts_over_and_a_deleted_copy_leaves_no_files`.
- AC-4: `crates/node/src/stock/stock_shards/tests.rs` `replicas_and_other_recoveries_are_failed_by_name`.
- AC-5: `crates/node/src/stock/stock_shards/tests.rs` `the_split_sends_stock_copies_to_the_stock_engine_and_marked_ones_on`.
