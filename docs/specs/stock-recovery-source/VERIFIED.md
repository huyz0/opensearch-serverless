# Verified: a stock primary recovers its replicas

Evidence for [SPEC.md](SPEC.md), each line a test run on the branch.

- AC-1: `crates/node/src/stock/stock_shards/primary_source_tests.rs` `a_rust_primary_recovers_a_replica_and_then_sends_it_every_write`.
- AC-2: `crates/node/src/stock/stock_shards/primary_source_tests.rs` `a_rust_primary_recovers_a_replica_and_then_sends_it_every_write`.
- AC-3: `crates/node/src/stock/stock_shards/primary_source_tests.rs` `a_rust_primary_recovers_a_replica_and_then_sends_it_every_write`.
- AC-4: `crates/node/src/stock/stock_shards/primary_source_tests.rs` `a_start_the_primarys_state_does_not_list_is_delayed_until_it_does`, `a_start_for_a_shard_not_held_here_is_a_shard_not_found`, `a_second_start_while_one_runs_and_a_relocation_are_refused`.
- AC-5: `crates/node/src/stock/stock_shards/primary_source_tests.rs` `writes_during_a_recovery_reach_the_copy`.
- AC-6: `crates/node/src/stock/stock_shards/primary_source_tests.rs` `a_recovery_failing_part_way_gives_back_its_copy_and_may_run_again`.
