# Verified: a stock primary sends its writes to its replicas

Evidence for [SPEC.md](SPEC.md), each line a test run on the branch.

- AC-1: `crates/node/src/stock/stock_shards/primary_writes_tests.rs` `a_primary_sends_each_bulk_to_its_replica_and_follows_its_checkpoint`.
- AC-2: `crates/node/src/stock/stock_shards/primary_writes_tests.rs` `a_primary_sends_each_bulk_to_its_replica_and_follows_its_checkpoint`.
- AC-3: `crates/node/src/stock/stock_shards/primary_writes_tests.rs` `a_primary_sends_each_bulk_to_its_replica_and_follows_its_checkpoint`.
- AC-4: `crates/node/src/stock/stock_shards/primary_writes_tests.rs` `a_replica_that_fails_the_phase_is_reported_stale_and_counted`, `a_replica_not_there_is_reported_but_not_listed_a_failure`.
- AC-5: `crates/node/src/stock/stock_shards/primary_writes_tests.rs` `a_bulk_whose_failed_copy_the_manager_does_not_take_is_refused`, `every_failed_copy_is_reported_before_the_bulk_is_refused`.
- AC-6: `crates/node/src/stock/stock_shards/primary_writes_tests.rs` `copies_not_tracked_are_counted_and_skipped`; `crates/node/src/stock/stock_shards/tests.rs` `a_new_primary_takes_writes_and_reads_them_back`.
- AC-7: `crates/node/src/stock/stock_shards/primary_writes_tests.rs` `an_in_sync_copy_no_longer_assigned_is_marked_stale_first`.
- AC-8: `crates/node/src/stock/stock_shards/primary_writes_tests.rs` `the_primary_phase_replicates_as_the_hop_does`, `a_replica_unreached_or_closed_is_reported_and_answered`.
- AC-9: `crates/node/src/stock/stock_shards/primary_broadcast_tests.rs` `a_refresh_and_a_flush_reach_the_replica_and_count_it`.
- AC-10: `crates/node/src/stock/stock_shards/primary_broadcast_tests.rs` `a_replica_failing_a_refresh_is_counted_and_not_reported`.
- AC-11: `crates/node/src/stock/stock_shards/tests.rs` `a_new_primary_takes_writes_and_reads_them_back` (its stats assertion).
