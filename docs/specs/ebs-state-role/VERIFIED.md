# EBS state role: verified

Run with `cargo test -p oss-state` (debug) on 2026-12-09. Each planted fault named was put in, seen to be found, and is the test that it is found. Provisional: sandbox, single thread.

- AC-1: `a_rough_network_with_crashes_and_partitions_stays_linearizable` (40 seeds, 3 replicas, 6 percent loss, 4 percent duplication, delays 1 to 8, crashes, partitions) and `five_replicas_survive_the_same_roughness` (20 seeds) in crates/state/tests/sim.rs: each run's violations list (one leader a term, equal digests at equal indexes, log matching) is empty. The checks were seen to fire in `a_follower_keeping_an_entry_that_conflicts_is_caught`.
- AC-2: the same two tests, and `a_calm_group_answers_and_is_linearizable`, `a_single_replica_and_five_replicas_work`, `the_group_makes_progress_after_the_chaos_stops`; the verdict runs the checker over every key. The checker was seen to fire in `the_stale_read_is_served_without_the_quorum_round`.
- AC-3: `a_deposed_leader_never_answers_a_stale_read` (the window of a cut-off leader that still leads while another has overwritten the key opened in only 1 of 60 seeds, so the assertion is weak by itself) and `the_stale_read_is_served_without_the_quorum_round` (red with `Bug::ReadWithoutQuorum`, found within 200 seeds).
- AC-4: `answering_before_the_persist_is_synced_is_caught` (`Bug::UngatedReplies`) and `a_vote_that_is_never_written_down_is_caught` (`Bug::ForgetVote`), each found within 400 seeds.
- AC-5: `a_follower_keeping_an_entry_that_conflicts_is_caught` (`Bug::KeepConflicting`).
- AC-6: `the_group_behind_the_register_seam_passes_the_kit`, `two_handles_on_one_group_pass_the_shared_checks`, `the_size_bound_is_held` in crates/state/tests/conformance.rs. NOT-RUN: the kit has no planted faults against the group (it has them against the kit itself, in crates/blob).
- AC-7: `losing_leadership_answers_waiting_writes_ambiguous_and_reads_not_leader` and `a_follower_redirects_and_a_refused_write_changes_nothing` in crates/state/src/raft/tests.rs.
- AC-8: `an_append_message_holds_at_most_the_batch_bounds`, `a_leader_holding_too_much_uncommitted_answers_busy` (raft/tests.rs) and `bad_keys_long_values_and_a_full_store_are_refused_without_a_change` (kv/tests.rs).
- AC-9: `one_seed_makes_one_run`.
- AC-10: `the_same_draw_gives_the_same_generation_on_every_replica` and `create_swap_delete_follow_the_register_contract` (kv/tests.rs).
- AC-11: `the_crate_makes_no_object_store_request`.

- AC-12: `what_was_synced_comes_back_with_truncations_applied` in crates/state/tests/wal.rs (300-byte segments, rolled).
- AC-13: `unsynced_bytes_may_be_lost_and_a_torn_tail_is_cut_off` (40 seeds).
- AC-14: `a_bad_frame_before_the_logs_end_refuses_to_start`, `a_gap_in_the_entries_is_corrupt_and_a_failed_sync_is_an_error`, `frames_round_trip_and_garbage_does_not_decode`. NOT-RUN: a test that the host halts on a failed sync other than through the rough simulation, where 0.3 percent of syncs fail.
- AC-15: the rough tests (now with 2 KiB segments and failing syncs) and `a_sync_that_does_not_sync_is_caught`, `a_new_segment_not_made_durable_is_caught`, `a_truncation_never_written_is_caught`, each found within 400 seeds in the first run.

Not found by simulation, so not claimed: a planted "commit an earlier term's entry by counting" and "a follower commits past what the append proved" were tried first and were not found in 400 and 600 seeds (the figure-8 interleaving needs a scripted scenario, and the second is unreachable as the leader sends `prev` at or above its commit); both were removed rather than kept as unproven switches. The figure-8 scenario is a follow-up.

Known limits of the log step, from its review: recovery reads the whole log into memory and a frame is read twice (restart cost grows until snapshots land); a bad frame at the very end of the last segment is treated as a torn tail even if it was synced (only a bad frame followed by a good one is refused); the simulated disk keeps a prefix of unsynced bytes, never later pages without earlier ones, and makes a truncate or a remove durable at once. A real-disk `Disk` implementation must come with chunked reads and a model of those.
- AC-16: `a_snapshot_reads_back_with_every_register`, `a_file_without_its_trailer_is_not_a_snapshot`, `pieces_copy_a_snapshot_and_a_gap_is_refused`, `pruning_keeps_the_named_snapshot_and_newer` in crates/state/tests/snapfile.rs.
- AC-17: `compacting_deletes_old_segments_and_recovery_starts_after_them`, `a_rebase_drops_every_entry_and_the_log_continues_after_it` (wal.rs); `compacting_before_the_snapshot_is_durable_is_caught` and `trusting_a_snapshot_without_a_trailer_is_caught` (snapshot.rs, each found within 120 seeds).
- AC-18: `chaos_with_snapshots_installs_and_stays_linearizable` (40 seeds, 150-byte pieces; asserts more than 5 installs and 200 snapshots), `five_replicas_with_snapshots`.
- AC-19: `a_cut_below_a_segment_start_is_taken_but_below_a_snapshot_is_corrupt`, `a_segment_that_does_not_start_where_the_last_ended_is_corrupt`, `a_newest_segment_that_lost_its_start_gets_a_fresh_one_so_old_ones_can_go`, `start_and_rebase_records_round_trip`. The simulation found two real faults here before these existed: a segment's start record written after the entries it precedes, and a cut below a deleted segment's end.
- AC-20: `failing_disks_stop_replicas_and_they_come_back_from_their_snapshots` (30 seeds, 4 percent failing syncs) and a one-off 400-seed sweep (3 or 5 replicas, snapshots every 5 to 24 entries, 700-byte segments, 0 to 3 percent failing syncs) that passed; the sweep is not kept in the tree. NOT-RUN: the pre-image overlay (the scan blocks applies today), snapshot pacing by bytes, snapshots from a real FsDisk.
