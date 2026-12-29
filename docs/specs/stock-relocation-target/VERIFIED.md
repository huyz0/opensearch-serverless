# Verified: copies relocating onto a Rust member

- AC-1: `crates/node/src/stock/stock_shards/relocation_tests.rs` `a_relocating_primary_hands_its_context_to_the_target_here`.
- AC-2: `crates/node/src/stock/stock_shards/relocation_tests.rs` `a_relocating_primary_hands_its_context_to_the_target_here`.
- AC-3: `crates/node/src/stock/stock_shards/relocation_tests.rs` `a_target_its_source_never_handed_off_to_is_not_opened` and `a_context_that_does_not_fit_the_target_is_refused`.
- AC-4: `crates/node/src/stock/stock_shards/relocation_tests.rs` `a_target_handed_its_context_takes_no_replica_phase`.
- AC-5: `crates/node/src/stock/data_plane/tests.rs` `a_stock_relocation_onto_the_member_opens_its_target` and `a_hybrid_relocation_onto_the_member_is_failed_by_name`.
- AC-7: `crates/node/src/stock/stock_shards/relocation_tests.rs` `a_target_whose_recovery_fails_after_the_handoff_is_failed_not_retried`.
- AC-8: `crates/node/src/stock/stock_shards/relocation_tests.rs` `a_handoff_sent_again_is_taken_once_and_a_replica_recovery_takes_none`.
- AC-9: `crates/node/src/stock/stock_shards/relocation_tests.rs` `a_relocated_primary_holds_new_fields_at_the_cluster_mapping`.
- Mutation check, run by hand on 2026-12-29: removing the gate set in `open_replica`, the `primary_relocation` check in `handoff.rs`, the fail-after-handoff branch in `recovery.rs` or the local checkpoint check in `primary_group.rs` each turns one of these tests red.
- AC-6: `docs/specs/stock-recovery-source/rig_replicas.py`, run 2026-12-29 against the 3.10.0 min rig with a debug member: `PASS rig-relocate: replica then primary relocated onto rust-rig-1; a Java replica of it counts all 3100 documents`. The member logged `stock relocation target took its primary context`, with no warning or error.
