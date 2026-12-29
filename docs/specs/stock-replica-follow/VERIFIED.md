# Verified: a stock replica follows a primary promoted elsewhere

- AC-1: `crates/stock-engine/tests/engine_terms.rs` `a_replica_reset_for_a_new_primary_drops_what_is_above_its_global_checkpoint`.
- AC-2: `crates/stock-engine/tests/engine_terms.rs` `a_reset_copy_promoted_before_any_resync_restores_its_history_from_the_translog`.
- AC-3: `crates/node/src/stock/stock_shards/replica_follow_tests.rs` `a_replica_follows_a_primary_promoted_elsewhere_and_takes_its_resync`.
- AC-4: `crates/node/src/stock/stock_shards/replica_follow_tests.rs` `a_replica_follows_a_primary_promoted_elsewhere_and_takes_its_resync`, and `crates/node/src/stock/stock_shards/recovery_tests.rs` `the_syncs_and_stray_requests_reach_only_the_copy_held`.
- AC-5: `crates/node/src/stock/stock_shards/replica_follow_tests.rs` `a_replica_with_nothing_above_its_checkpoint_only_takes_the_term`.
- AC-6: `crates/node/src/stock/stock_shards/replica_follow_tests.rs` `a_primary_held_here_does_not_follow_a_newer_term_as_a_replica`.
- AC-7: `docs/specs/stock-recovery-source/rig_replicas.py`, run 2026-12-29 against the 3.10.0 min rig with a debug member: `PASS rig-follow: Rust replica followed the Java replica promoted on stock-0 as Q8ST2A28RF--89qXthDZkg and holds 3100 operations`. Run again on the final build with all four cases: each PASS, the follow case as `R3hzVYLpTQmfqVETq0kENQ`. The member logged `stock replica detected a new primary` with primary term 2, global checkpoint 2099 and max sequence number 2099, so it took the term without a reset.
- AC-8: `crates/node/src/stock/stock_shards/promotion_tests.rs` `a_copy_reset_for_another_primary_restores_its_history_when_promoted`. With the restore removed from `promotion.rs`, it fails at `(0, 0)`.
- AC-9: `crates/node/src/stock/stock_shards/replica_follow_tests.rs` `a_failed_reset_fails_the_copy_and_lets_it_go`.
- AC-10: `crates/node/src/stock/stock_shards/replica_follow_tests.rs` `the_new_primarys_first_write_follows_and_its_resync_keeps_it`.
