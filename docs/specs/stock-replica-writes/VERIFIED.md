# Verified: a stock replica takes its primary's writes

Evidence for [SPEC.md](SPEC.md), each line a test run on the branch.

- AC-1: `crates/node/src/stock/stock_shards/replica_writes_tests.rs` `a_replica_takes_its_primarys_writes_at_their_numbers`.
- AC-2: `crates/node/src/stock/stock_shards/replica_writes_tests.rs` `a_replica_takes_its_primarys_writes_at_their_numbers`.
- AC-3: `crates/node/src/stock/stock_shards/replica_writes_tests.rs` `a_recovering_copy_takes_writes_and_leaves_refreshes_to_its_recovery`.
- AC-4: `crates/node/src/stock/stock_shards/replica_writes_tests.rs` `refreshes_and_flushes_reach_an_open_copy`.
- AC-5: `crates/node/src/stock/stock_shards/replica_writes_tests.rs` `phases_for_another_copy_or_term_and_resyncs_are_refused`.
