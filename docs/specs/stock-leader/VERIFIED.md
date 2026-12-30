# Stock cluster leader: verified

2026-12-29, on the branch of its PR. `cargo test -p oss-stock-leader`: 16 passed, one `it` binary. `cargo llvm-cov -p oss-stock-leader`: 98.8% of lines. `cargo mutants -p oss-stock-leader`: 71 mutants, none missed (missed at first: `is_empty` always true, and an expired run's place kept by its key; tests now assert both). `scripts/tree-checks.sh`: exit 0.

- AC-1: `runs_come_up_by_priority_then_submission_and_take_every_task_of_their_key`, `runs_taken_with_their_key_leave_no_trace_behind`, `a_submission_gets_ids_in_order_and_an_empty_one_is_refused` in crates/stock-leader/tests/it/tasks.rs.
- AC-2: `the_queue_refuses_a_submission_past_its_bound_whole` in crates/stock-leader/tests/it/tasks.rs, `a_full_queue_refuses_through_the_service` in crates/stock-leader/tests/it/service.rs.
- AC-3: `a_submission_expires_with_its_tasks_and_leaves_the_rest_of_its_key`, `a_task_taken_by_a_batch_never_expires`, `draining_removes_every_task_in_submission_order` in crates/stock-leader/tests/it/tasks.rs.
- AC-4: `pending_lists_the_executing_batch_then_runs_by_priority`, `the_next_deadline_is_the_earliest_queued_time_out`, `priorities_have_the_java_names_and_bytes` in crates/stock-leader/tests/it/tasks.rs.
- AC-5: `a_batch_that_changes_nothing_ends_at_once_with_each_outcome`, `a_changed_state_is_patched_published_and_its_tasks_wait_for_the_commit`, `routing_moves_its_own_version_and_a_failed_publication_fails_the_tasks_it_carried` in crates/stock-leader/tests/it/service.rs.
- AC-6: `a_node_not_leading_runs_nothing_and_stepping_down_fails_the_queue`, `queued_tasks_time_out_with_their_time_out` in crates/stock-leader/tests/it/service.rs.
- AC-7: `scripts/check-layering.py` ok (in tree-checks); coverage above.

A code review (subagent) found two blocking issues, both fixed: refused tasks waited for the commit and a failed commit overwrote their failure (now told at once, as `notifyFailedTasks`); runs whose tasks an earlier batch took stayed in the queue unbounded (now removed with their key's batch).

Slice 2, 2026-12-29, on the branch of its PR. `cargo test -p oss-stock-leader`: 29 passed. `cargo llvm-cov -p oss-stock-leader`: 98.0% of lines (publication/mod.rs 96.9%). `cargo mutants` on src/publication: none missed (missed at first: `is_committed` always false, and a redundant cancelled check in `cancel`, now removed; a test asserts the first).

- AC-8: `managers_go_first_and_only_a_node_in_the_previous_state_gets_a_diff`, `faulty_nodes_given_at_the_start_are_never_sent_the_state`, `a_refused_diff_is_sent_again_whole_and_a_refused_whole_state_fails_the_node` in crates/stock-leader/tests/it/publication.rs.
- AC-9: `a_quorum_commits_and_the_round_finishes_once_every_node_applied` in crates/stock-leader/tests/it/publication.rs.
- AC-10: `a_refused_acceptance_fails_that_node`, `a_round_whose_live_nodes_cannot_make_a_quorum_fails`, `the_coordination_state_decides_acceptances_and_quorums` in crates/stock-leader/tests/it/publication.rs.
- AC-11: `a_time_out_before_the_commit_fails_every_node_still_in_the_round`, `a_time_out_after_the_commit_ends_the_round_and_it_finishes_when_the_local_node_applies`, `a_local_node_that_fails_to_apply_fails_the_round`, `a_vote_after_a_failed_round_is_dropped`, `the_local_node_must_be_in_the_published_state`, `target_states_carry_the_java_names` in crates/stock-leader/tests/it/publication.rs.

A code review (subagent) found one blocking issue, fixed: a vote in an acceptance that came after the round finished was lost (now `Effect::Join` at once, as `onJoin` after `receivedJoinsProcessed`); and two minor ones, fixed: votes are handed back only on success, and the applied nodes are read after the host applies (`completed_nodes`) rather than snapshotted at the end.

Bodies, 2026-12-30, on the branch of its PR. `cargo test -p oss-stock-leader`: 32 passed. `cargo llvm-cov`: publication/bodies.rs 100% of lines. `cargo mutants` on src/publication/bodies.rs: 6 mutants, all unviable (none missed).

- AC-12: `the_whole_state_is_written_once_and_reads_back`, `the_diff_is_written_once_and_makes_the_state_of_the_previous_one`, `a_body_past_the_limit_is_refused` in crates/stock-leader/tests/it/bodies.rs.

Joins, 2026-12-30, on the branch of its PR. `cargo test -p oss-stock-leader`: 44 passed. `cargo llvm-cov`: joins/mod.rs and joins/validate.rs 100% of lines. `cargo mutants` on src/joins and src/service.rs: 94 mutants, none missed (missed at first: a known node rejoining unvalidated, an index at exactly 2.0.0, a node with the decommissioned attribute but another value; tests now assert all three).

- AC-13: `a_node_not_leading_fails_every_join`, `new_nodes_are_added_and_known_ones_succeed_as_they_are`, `a_batch_that_adds_nothing_still_publishes_so_the_joiner_finishes_its_join`, `a_known_node_with_new_roles_is_replaced` in crates/stock-leader/tests/it/joins.rs.
- AC-14: `a_node_at_another_version_is_refused_in_the_java_words`, `a_cluster_with_an_older_node_refuses_a_newer_one_on_the_minimum`, `indices_must_be_readable_by_the_joining_node`, `a_node_with_a_decommissioned_attribute_is_refused_while_decommissioning`, `remote_store_and_remote_publication_nodes_are_refused`, `a_node_clashing_by_address_or_id_is_refused`, `a_node_clashing_with_one_added_earlier_in_the_batch_is_refused` in crates/stock-leader/tests/it/joins.rs.
- AC-15: `a_joining_manager_fills_in_the_id_of_the_exclusion_naming_it` in crates/stock-leader/tests/it/joins.rs.

A code review (subagent) found two blocking issues, both fixed: the created version was read unmasked, so every real index refused every joiner (now read as the wire id, with tests on a value a Java manager wrote); a batch that added nothing published nothing, where the Java forces a publication so the joiner finishes its join. Minor ones, fixed: refusals carry the Java exception's name; the remote-node test matches the Java's predicates and a state holding a remote node takes no join; the last eligible node of a name fills its exclusion; clashes within a batch are tested.

Join requests, 2026-12-30, on the branch of its PR. `cargo test -p oss-stock-leader`: 55 passed. `cargo llvm-cov`: joins/intake.rs 99% and joins/validate.rs 100% of lines. `cargo mutants` on joins/intake.rs, joins/validate.rs and publication/bodies.rs: 105 mutants, 69 caught, 36 unviable, none missed.

- AC-16: `the_elected_manager_has_the_joiner_validate_then_submits_its_task`, `a_failed_validation_refuses_the_join`, `the_elected_manager_runs_the_built_in_validators_before_validation`, `a_refused_vote_refuses_the_join`, `a_request_validated_after_the_role_changed_goes_to_the_new_one` in crates/stock-leader/tests/it/intake.rs.
- AC-17: `a_candidate_holds_the_latest_request_of_each_node_until_it_wins`, `a_candidate_that_follows_refuses_what_it_held_and_later_requests`, `a_candidate_holds_at_most_its_bound`, `a_vote_that_wins_is_held_then_elects_with_the_batch`, `a_higher_term_vote_makes_a_leader_or_follower_hold_the_request` in crates/stock-leader/tests/it/intake.rs; `the_validation_body_is_the_state_alone_once_per_state` in crates/stock-leader/tests/it/bodies.rs.

A code review (subagent) found three blocking issues, all fixed: the built-in validators did not run before the joiner's validation (they run first in the Java, recovered or not); the accumulator was chosen by the role before the vote, where a higher-term vote makes a leader or follower stand again; nothing told the host that a request's vote won the election (now `JoinStep::Won`, after the request is held). Minor ones, fixed: a request past the candidate bound is refused before its vote counts; `Votes::vote` documents `ensureTermAtLeast` and ignoring refusals once won; impossible role changes assert; the order and the cause in the message are documented. Not done: a fixture of a Java node's `join/validate_compressed` bytes (none recorded; the body reuses the publication's payload writer, which the member reads from Java).

Followers checker, 2026-12-30, on the branch of its PR. `cargo test -p oss-stock-leader`: 63 passed. `cargo llvm-cov`: followers.rs 100% of lines. `cargo mutants` on followers.rs: 36 mutants, 27 caught, 9 unviable, none missed.

- AC-18: `every_other_node_is_checked_at_once_managers_first`, `the_next_check_goes_out_an_interval_after_the_answer`, `a_node_fails_after_the_retry_count_of_failures_in_a_row`, `an_unreachable_or_unhealthy_node_fails_at_once`, `a_dropped_connection_fails_a_checked_node`, `a_failed_node_gets_no_checker_until_it_leaves_and_rejoins`, `clearing_stops_every_checker`, `an_answer_to_a_check_of_a_node_removed_and_back_is_ignored` in crates/stock-leader/tests/it/followers.rs.

A code review (subagent) found no blocking issue. Minor ones, fixed: the faulty and known nodes are nodes, as a publication starts with them; the module doc says the host reports exactly one answer per check, a time-out as a failure, sends the current term, and submits `node-left` at `IMMEDIATE` while leading; the publication doc no longer says the checker's failures go to a round mid-way; a stale answer after a node left and came back is tested.

Lag detector, 2026-12-30, on the branch of its PR. `cargo test -p oss-stock-leader`: 68 passed. `cargo llvm-cov`: lag.rs 99% of lines. `cargo mutants` on lag.rs: 31 mutants, 28 caught, 3 unviable, none missed.

- AC-19: `a_node_behind_a_completed_publication_a_time_out_later_is_lagging`, `a_node_that_applies_in_time_is_not_lagging`, `a_node_that_leaves_drops_its_checks_and_starts_afresh_when_back`, `past_the_bound_the_newest_check_replaces_the_last_and_the_time_out_is_dynamic`, `a_new_process_with_the_same_id_is_another_node` in crates/stock-leader/tests/it/lag.rs.

A code review (subagent) found one blocking issue, fixed: past the bound a new check was dropped, so a node that caught up to a kept version but never to the dropped one went unreported; now the newest check replaces the last one. Minor ones, fixed: the tracked nodes are the publication's `DiscoveryNodes`, as the followers checker takes them; the host contract (committed completion, acks from other nodes, one report per check) is documented; a zero time-out and a bound under two are raised; `wake` keeps no extra lists; a new process with the same id is tested.

Reconfigurator, 2026-12-30, on the branch of its PR. `cargo test -p oss-stock-leader`: 74 passed, among them the 43 examples of the Java's `ReconfiguratorTests.testReconfigurationExamples`. `cargo llvm-cov`: reconfigure.rs 97% of lines. `cargo mutants` on reconfigure.rs: 41 mutants, 33 caught, 8 unviable, none missed (missed at first: the quorum fallback and the `zen1` test, now tested; retiring a node no longer eligible that is only in the committed configuration changes nothing, so only the accepted one is checked).

- AC-20: `the_java_reconfiguration_examples`, `a_better_configuration_without_a_live_quorum_is_not_taken`, `ineligible_live_nodes_neither_join_nor_count`, `the_java_dynamic_setting_examples`, `every_configuration_of_seven_nodes_tolerates_the_java_losses`, `the_configuration_follows_the_voters_and_retires_excluded_and_ineligible_nodes` in crates/stock-leader/tests/it/reconfigure.rs.

A code review (subagent) found no blocking issue and confirmed the 43 examples match the Java's line for line. Minor ones, fixed: the ineligible-node test now fails if they were counted; `testDynamicSetting`'s examples and `testAutoShrinking`/`testManualShrinking`'s properties are ported, the properties exhaustively over seven nodes; a node id listed twice counts once; the Java's two assertions are debug assertions; the size rule's doc is exact.
