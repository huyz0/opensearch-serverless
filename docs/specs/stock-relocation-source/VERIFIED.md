# Verified: a primary relocating off a Rust member

- AC-1: `crates/node/src/stock/stock_shards/relocation_source_tests.rs` `a_rust_primary_hands_off_to_its_relocation_target_and_then_refuses_writes`.
- AC-2: `crates/node/src/stock/stock_shards/relocation_source_tests.rs` `a_rust_primary_hands_off_to_its_relocation_target_and_then_refuses_writes`.
- AC-3: `crates/node/src/stock/stock_shards/relocation_source_tests.rs` `a_rust_primary_hands_off_to_its_relocation_target_and_then_refuses_writes`.
- AC-4: `crates/node/src/stock/stock_shards/relocation_source_tests.rs` `a_handoff_waits_for_the_operations_under_way` and `a_write_while_the_permits_are_blocked_is_routed_again`.
- AC-5: `crates/node/src/stock/stock_shards/relocation_source_tests.rs` `a_refused_handoff_leaves_the_source_the_primary` and `a_relocation_cancelled_while_its_context_is_sent_leaves_the_source_the_primary`.
- AC-6: `crates/node/src/stock/stock_shards/relocation_source_tests.rs` `a_relocation_cancelled_after_the_handoff_fails_the_source_once`, `a_relocation_moved_to_another_target_fails_the_source_and_one_done_does_not` and `a_failure_report_the_manager_did_not_take_is_sent_again`.
- Mutation check, run by hand on 2026-12-29: removing the abort, the second relocating check, the routed check on a cancel or the owed report each turns one of these tests red.
- AC-7: `crates/node/src/stock/stock_shards/relocation_source_tests.rs` `a_relocated_source_recovers_no_other_copy`.
- AC-8: `crates/node/src/stock/stock_shards/permits.rs` `a_block_waits_for_the_permits_held_and_refuses_new_ones`.
- AC-9: `docs/specs/stock-recovery-source/rig_replicas.py`, run on 2026-12-29 against the 3.10.0 min rig with a debug member, printed `PASS rig-relocate-off: Rust primary relocated onto stock-1 under writes; it counts all 21260 documents, checkpoints at 21259`, in a run of all six cases that all passed. An earlier run logged `stock primary handed off to its relocation target` and no warning or error.
- Reviews: two independent code reviews said "merge after fixes" and agreed on the second relocating check, exact cancel detection and the owed report; each is fixed and tested. Both found the broadcast taking its permit after its primary phase (fixed) and replica recoveries waiting apart from the permits (refused at the handoff).
