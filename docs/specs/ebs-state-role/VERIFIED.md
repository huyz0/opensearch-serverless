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

Not found by simulation, so not claimed: a planted "commit an earlier term's entry by counting" and "a follower commits past what the append proved" were tried first and were not found in 400 and 600 seeds (the figure-8 interleaving needs a scripted scenario, and the second is unreachable as the leader sends `prev` at or above its commit); both were removed rather than kept as unproven switches. The figure-8 scenario is a follow-up.
