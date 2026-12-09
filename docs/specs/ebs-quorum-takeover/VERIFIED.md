# Verified: quorum write log, takeover

Each planted fault named was put in, seen to fail the test named, and taken out.

- AC-1: NOT-RUN: sub-slice 3b, not built yet.
- AC-2: NOT-RUN: sub-slice 3b, not built yet.
- AC-3: NOT-RUN: sub-slice 3b, not built yet.
- AC-4: NOT-RUN: sub-slice 3b, not built yet.
- AC-5: NOT-RUN: sub-slice 3c, not built yet.
- AC-6: NOT-RUN: sub-slice 3e, not built yet.
- AC-7: NOT-RUN: sub-slice 3d, not built yet.
- AC-8: NOT-RUN: sub-slice 3e, not built yet.
- AC-9: NOT-RUN: sub-slice 3d, not built yet.
- AC-10: NOT-RUN: sub-slice 3d, not built yet.
- AC-11: NOT-RUN: sub-slice 3b, not built yet.
- AC-12: NOT-RUN: sub-slice 3b, not built yet.
- AC-13: NOT-RUN: sub-slice 3b, not built yet.
- AC-14: NOT-RUN: sub-slice 3b, not built yet.
- AC-15: NOT-RUN: sub-slice 3c, not built yet.
- AC-16: NOT-RUN: sub-slice 3b, not built yet.
- AC-17: NOT-RUN: sub-slice 3c, not built yet.
- AC-18: NOT-RUN: sub-slice 3d, not built yet.
- AC-19: `the_writers_transport_peer_seals_reads_and_recovers_a_sealed_epoch` (red with the seal's confirmed entry taken from its last, with `Lacks` mapped to `More`, with recovers sent as appends, with the read's incarnation dropped, with entry ranges counted from the buffer's start, and with the read's byte bound not clamped), `the_writers_transport_peer_appends_and_reads_refusals_off_and_unknown_nodes` (red with `Off` mapped to a refusal on seal, read and recover), in crates/node/tests/ebs_quorum_log_boot/peer.rs; `a_read_answer_fills_the_cleared_buffer_from_its_start` (red with the buffer not cleared), `an_answer_no_replica_gives_for_the_range_is_a_peer_error` (red with the shape check dropped, with any `Done` accepted, and with the largest-answer check dropped), `entries_past_the_transport_pool_fail_and_leave_the_buffer` (red with nothing reserved), `refusals_carry_through_and_a_starting_replica_is_a_peer_error`, in crates/node/src/quorum_peer/tests.rs.
