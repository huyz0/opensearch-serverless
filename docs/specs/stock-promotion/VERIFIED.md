# Verified: a stock replica promoted to primary

- AC-1: `crates/node/src/stock/stock_shards/promotion_tests.rs` `a_promoted_replica_fills_its_gaps_and_resyncs_its_copies`.
- AC-2: `crates/node/src/stock/stock_shards/promotion_tests.rs` `a_promoted_replica_fills_its_gaps_and_resyncs_its_copies`.
- AC-3: `crates/node/src/stock/stock_shards/promotion_tests.rs` `a_promoted_replica_fills_its_gaps_and_resyncs_its_copies`.
- AC-4: `crates/node/src/stock/stock_shards/promotion_tests.rs` `a_copy_failing_the_resync_is_reported_and_kept_in_sync`.
- AC-5: `crates/node/src/stock/stock_shards/promotion_tests.rs` `a_promotion_of_a_copy_not_held_or_another_copy_is_refused`.
- AC-8: `crates/node/src/stock/stock_shards/promotion_tests.rs` `a_resync_the_manager_does_not_take_fails_the_primary`.
- AC-9: `crates/node/src/stock/stock_shards/promotion_tests.rs` `a_copy_with_nothing_above_its_checkpoint_still_sends_its_trim`.
- AC-10: `crates/node/src/stock/stock_shards/promotion_tests.rs` `the_members_engine_resyncs_on_a_thread_of_its_own`.
- AC-6: `crates/stock-engine/tests/engine_terms.rs` `a_promoted_copy_fills_the_numbers_its_old_primary_gave_out`.
- AC-7: `docs/specs/stock-recovery-source/rig_replicas.py`, run 2026-12-29 against the 3.10.0 min rig with a debug member: `PASS rig-promotion: Rust replica promoted, Java copy recovered from it and counts all 3100 documents`. The member logged `stock primary resync completed` with 0 operations, since the global checkpoint covered every operation and no other copy was left. With three copies (a Java primary, plus a Java and a Rust replica), the manager promoted the Java replica, so the rig did not run a resync to a Java replica.
