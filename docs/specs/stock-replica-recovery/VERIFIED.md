# Verified: a stock replica recovers from its primary

Evidence for [SPEC.md](SPEC.md), each line a test run on the branch.

- AC-1: `crates/node/src/stock/stock_shards/recovery_tests.rs` `a_replica_recovers_its_primarys_files_and_operations_then_opens`.
- AC-2: `crates/node/src/stock/stock_shards/recovery_tests.rs` `a_copy_that_holds_files_recovers_by_sequence_number`.
- AC-3: `crates/node/src/stock/stock_shards/recovery_tests.rs` `a_primary_not_ready_is_asked_again_and_another_failure_fails_the_copy`, `a_copy_no_longer_assigned_stops_its_recovery`, `a_recovered_copy_unassigned_before_it_opens_is_let_go_and_a_deleted_one_removed`, `a_recovery_the_source_cancels_starts_again_without_a_failure`, `start_failures_are_told_apart_as_java_does`.
- AC-4: `crates/node/src/stock/stock_shards/recovery_tests.rs` `a_replica_recovers_its_primarys_files_and_operations_then_opens` (every request sent twice), `a_request_sent_again_gets_its_first_answer_a_failure_included`, `the_syncs_and_stray_requests_reach_only_the_copy_held`.
- AC-5: `crates/node/src/stock/stock_shards/recovery_tests.rs` `a_replica_recovers_its_primarys_files_and_operations_then_opens` (a sync while recovering), `the_syncs_and_stray_requests_reach_only_the_copy_held`.
- AC-6: `crates/node/src/stock/stock_shards/recovery_tests.rs` `a_member_holding_no_stock_shards_adds_no_replica_actions`.
