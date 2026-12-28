# Verified: a stock replica recovers from its primary

Evidence for [SPEC.md](SPEC.md), each line a test run on the branch.

- AC-1: `crates/node/src/stock/stock_shards/recovery_tests.rs` `a_replica_recovers_its_primarys_files_and_operations_then_opens`.
- AC-2: `crates/node/src/stock/stock_shards/recovery_tests.rs` `a_copy_that_holds_files_recovers_by_sequence_number`.
- AC-3: `crates/node/src/stock/stock_shards/recovery_tests.rs` `a_primary_not_ready_is_asked_again_and_another_failure_fails_the_copy`, `a_copy_no_longer_assigned_stops_its_recovery`, `start_failures_are_told_apart_as_java_does`.
- AC-4: `crates/node/src/stock/stock_shards/recovery_tests.rs` `a_replica_recovers_its_primarys_files_and_operations_then_opens` (every request sent twice), `the_syncs_and_stray_requests_reach_only_the_copy_held`.
- AC-5: `crates/node/src/stock/stock_shards/recovery_tests.rs` `the_syncs_and_stray_requests_reach_only_the_copy_held`.
- AC-6: `crates/node/src/stock/stock_shards/recovery_tests.rs` `a_member_holding_no_stock_shards_adds_no_replica_actions`.
