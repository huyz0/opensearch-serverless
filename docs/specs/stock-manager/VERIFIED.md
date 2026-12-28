# Stock cluster manager, slice 1: verified

2026-12-28, on the branch of its PR. `cargo test -p oss-stock-manager`: 40 passed, one `it` binary. `cargo llvm-cov -p oss-stock-manager`: 100% of lines, 98.3% of regions. `scripts/tree-checks.sh`: exit 0.

- AC-1: `pre_vote_requests`, `pre_vote_response`, `the_refusal_and_node_text_are_the_javas` in crates/stock-manager/tests/it/wire.rs, against rows `ManagerRecordings.java` wrote from the 3.10.0 jars.
- AC-2: crates/stock-manager/tests/it/state.rs (`initial_state_is_set_once`, `start_join_before_and_after_bootstrap`, `join_before_bootstrap_is_refused`, `join_after_a_restart_needs_a_new_term_first`, `join_to_another_node_is_refused`, `join_of_another_term_is_refused`, `a_fresher_joiner_is_refused`, `an_older_or_equal_joiner_wins_the_election`, `a_vote_outside_the_configuration_does_not_win`, `an_election_needs_both_configurations`, `a_client_value_after_winning`, `client_value_refusals`, `one_reconfiguration_at_a_time`, `the_committed_configuration_never_changes_by_a_value`, `vote_collection`, `committing_changes_only_what_moves`) and crates/stock-manager/tests/it/publish.rs (`publish_requests`, `publish_responses_commit_on_a_quorum`, `publish_response_refusals`, `a_reconfiguration_commits_only_with_both_quorums`, `commit_refusals`).
- AC-3: `one_manager_and_one_state_per_term_and_version`, `the_same_holds_over_many_terms_with_rival_candidates` in crates/stock-manager/tests/it/safety.rs. Seen red: with a start-join accepting an equal term, both failed ("several managers ... for term"); with the quorum rule counting any one vote, the rival-candidate run failed. Restored, both pass. The Java-shaped run alone did not catch the one-vote quorum (its terms rarely see two candidates), which is why the rival run exists.
- AC-4: crates/stock-manager/tests/it/prevote.rs (`answers_while_a_candidate`, `refuses_others_while_following_a_leader_but_answers_the_leader`, `the_only_node_starts_an_election_on_its_own_answer`, `another_node_can_be_the_quorum_and_silence_is_none`, `fresher_answers_are_ignored_older_terms_count`, `a_closed_round_starts_nothing`, `an_ineligible_answer_never_makes_a_quorum`, `the_local_response_is_read_at_every_answer`).
- AC-5: `scripts/check-layering.py` ok (in tree-checks); coverage above.
- AC-6: `a_failed_write_answers_nothing_and_moves_nothing`, `a_bootstrap_state_must_be_a_bootstrap_state` in crates/stock-manager/tests/it/edges.rs.

## Slice 2

2026-12-28, on the branch of its PR. `cargo test -p oss-stock-manager`: 50 passed. `cargo llvm-cov -p oss-stock-manager`: 95.6% of lines, 99.4% of regions (`disk/mod.rs` 98.9% of lines). `scripts/tree-checks.sh`: exit 0.

- AC-7: `a_fresh_disk_starts_empty_with_a_new_node_id`, `term_and_state_survive_a_restart_and_the_node_id_is_kept`, `a_term_change_rewrites_the_manifest_alone`, `only_indices_at_a_new_version_are_written`, `a_deleted_index_loses_its_file`, `files_a_crash_left_unnamed_are_removed_at_open` in crates/stock-manager/tests/it/disk.rs.
- AC-8: `a_damaged_file_is_refused`, `an_index_too_large_for_the_limit_is_refused_and_poisons`, `a_failed_write_keeps_the_old_values_and_poisons_until_reopened`, `coordination_runs_over_the_disk_and_a_restart_keeps_its_vote` in crates/stock-manager/tests/it/disk.rs.
