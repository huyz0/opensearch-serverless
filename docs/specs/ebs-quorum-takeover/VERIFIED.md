# Verified: quorum write log, takeover

Each planted fault named was put in, seen to fail the test named, and taken out.

- AC-1: `a_dead_writers_epoch_closes_at_its_last_acked_entry_and_fences_it` (red with recovery skipped), `a_lagging_peer_is_filled_from_its_own_last_entry` (red with `L` the lowest last answered, and with recovery skipped), in crates/writer/tests/it/quorum_log/close.rs.
- AC-2: `a_dead_writers_epoch_closes_at_its_last_acked_entry_and_fences_it` (the old writer's next append answers `Unknown { end: true }` and no peer holds it; red with a seal quorum of one), in crates/writer/tests/it/quorum_log/close.rs.
- AC-3: `two_successors_at_once_close_at_one_l_with_identical_bytes` (one `L` in the register, identical bytes on both peers), in crates/writer/tests/it/quorum_log/close.rs. No planted fault: both successors seal the same two peers and reach the same `L`, so a loser keeping its own `L` instead of the register's is not told apart (both reviews noted it); a case with two different `L`s is left for the kill test of 3e.
- AC-4: `without_a_seal_quorum_nothing_is_written` (red with a seal quorum of one), in crates/writer/tests/it/quorum_log/close.rs.
- AC-5: NOT-RUN: sub-slice 3c, not built yet.
- AC-6: NOT-RUN: sub-slice 3e, not built yet.
- AC-7: NOT-RUN: sub-slice 3d, not built yet.
- AC-8: NOT-RUN: sub-slice 3e, not built yet.
- AC-9: NOT-RUN: sub-slice 3d, not built yet.
- AC-10: NOT-RUN: sub-slice 3d, not built yet.
- AC-11: `a_lagging_peer_is_filled_from_its_own_last_entry`, `a_peer_lacking_entries_below_every_holders_trim_is_skipped_and_counted` (red with `one_copy` counted at one holder), `an_entry_above_the_confirmed_one_that_no_answer_holds_fails_the_close` (red with every uncovered entry skipped), `a_close_reads_and_recovers_in_few_calls` (three seals, one read, one recovered run for 36 entries; red with recovery skipped), in crates/writer/tests/it/quorum_log/close.rs.
- AC-12: `losing_the_replica_holding_l_after_the_seal_fails_the_close` (red with `L` the lowest last answered). A read failure mapped to an empty answer stays red only through the empty-answer check: the two checks overlap.
- AC-13: `a_seal_answer_from_another_incarnation_is_not_counted` (red with every seal answer counted), in crates/writer/tests/it/quorum_log/close.rs.
- AC-14: `a_successor_dying_mid_recovery_leaves_the_epoch_for_the_next` (red with recovery skipped), in crates/writer/tests/it/quorum_log/close.rs.
- AC-15: NOT-RUN: sub-slice 3c, not built yet.
- AC-16: `an_epoch_of_two_fragments_is_not_closed` (nothing sealed; red with the first of several fragments taken), in crates/writer/tests/it/quorum_log/close.rs. Register moves during a close (D10): `a_register_moved_by_a_live_predecessor_is_closed_on_its_new_generation` (red with no retry after a conflict).
- AC-17: NOT-RUN: sub-slice 3c, not built yet.
- AC-18: NOT-RUN: sub-slice 3d, not built yet.
- AC-19: `the_writers_transport_peer_seals_reads_and_recovers_a_sealed_epoch` (red with the seal's confirmed entry taken from its last, with `Lacks` mapped to `More`, with recovers sent as appends, with the read's incarnation dropped, with entry ranges counted from the buffer's start, and with the read's byte bound not clamped), `the_writers_transport_peer_appends_and_reads_refusals_off_and_unknown_nodes` (red with `Off` mapped to a refusal on seal, read and recover), in crates/node/tests/ebs_quorum_log_boot/peer.rs; `a_read_answer_fills_the_cleared_buffer_from_its_start` (red with the buffer not cleared), `an_answer_no_replica_gives_for_the_range_is_a_peer_error` (red with the shape check dropped, with any `Done` accepted, and with the largest-answer check dropped), `entries_past_the_transport_pool_fail_and_leave_the_buffer` (red with nothing reserved), `refusals_carry_through_and_a_starting_replica_is_a_peer_error`, in crates/node/src/quorum_peer/tests.rs.
