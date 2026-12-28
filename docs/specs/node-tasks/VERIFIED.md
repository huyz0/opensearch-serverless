# Tasks for by-query and reindex: verified

Run 2026-11-27 in a Linux cloud sandbox (emulator store, so numbers are provisional). Coverage and mutants were not run in the sandbox.

- AC-1: `a_background_request_answers_a_task_that_finishes_with_the_synchronous_counts` and `update_by_query_and_reindex_run_as_tasks_too` in crates/node/tests/server/tasks_route.rs
- AC-2: `a_background_request_answers_a_task_that_finishes_with_the_synchronous_counts` in crates/node/tests/server/tasks_route.rs and `the_listing_has_running_tasks_only_and_filters_by_action` in crates/node/src/by_query/tasks/tests.rs
- AC-3: `cancel_stops_a_running_task_and_a_finished_one_is_not_found` in crates/node/tests/server/tasks_route.rs
- AC-4: `a_failing_task_has_an_error_and_a_refusal_stays_synchronous` in crates/node/tests/server/tasks_route.rs
- AC-5: `the_thirty_third_running_task_is_refused` in crates/node/tests/server/tasks_route.rs, `the_running_and_kept_bounds_hold`, `a_finished_task_expires_and_the_budget_bounds_a_start` and `an_entry_over_its_bound_drops_failures_and_truncates_text` in crates/node/src/by_query/tasks/tests.rs
- AC-6: `a_thread_that_ends_without_a_result_frees_its_slot` and `ids_start_at_the_start_time_and_name_their_node` in crates/node/src/by_query/tasks/tests.rs
- AC-7: `another_nodes_or_a_malformed_id_is_refused` in crates/node/tests/server/tasks_route.rs and the request count in `a_background_request_answers_a_task_that_finishes_with_the_synchronous_counts`
- AC-9: `another_nodes_task_is_read_and_cancelled_through_it` and `a_node_that_cannot_be_reached_is_not_found` in crates/node/tests/server/tasks_forward.rs, and `a_request_is_a_flag_and_a_number_and_refuses_every_cut` and `an_answer_is_a_status_and_a_body_and_refuses_every_cut` in crates/transport/tests/it/wire/tasks.rs
- AC-8: `the_compatibility_notes_record_each_difference` in crates/node/src/by_query/tasks/tests.rs
- AC-10: `a_wait_for_completion_read_answers_when_the_task_ends_and_504s_at_its_timeout` in crates/node/tests/server/tasks_route.rs and `a_wait_answers_when_the_task_has_ended_and_not_before`, `a_wait_past_its_deadline_is_a_504_timeout_exception_naming_the_task`, `a_refusal_is_answered_at_once_but_a_503_is_retried_until_the_deadline`, `the_timeout_is_clamped_to_the_node_maximum_and_a_slot_is_released_on_every_exit` in crates/node/src/by_query/tasks_wait_tests.rs
- AC-11: `a_running_task_shows_its_counts_so_far_and_a_listing_shows_them_only_when_detailed` in crates/node/src/by_query/tasks/tests.rs and `a_running_task_has_a_status_that_the_finished_read_keeps` in crates/node/tests/server/tasks_route.rs
- AC-12: `a_listing_and_a_cancel_describe_the_node_from_its_lease_or_fall_back_to_its_id` in crates/node/src/by_query/tasks/tests.rs
- AC-13: `a_by_query_task_is_its_submitters_while_running_and_when_finished` and `a_call_to_a_peer_names_the_user_who_asked` in crates/node/tests/server/tasks_route.rs, `a_peer_call_reaches_an_owned_task_only_as_its_owner` in crates/node/src/by_query/tasks/owner_tests.rs
- AC-14: `a_cancel_that_waits_answers_once_the_task_has_ended_and_times_out_while_it_runs` in crates/node/tests/server/tasks_cancel_wait.rs (seen red, 400 unrecognized parameters)

## Cancellation fixture entry and completion acknowledgements

Main f4254c78 post-merge runs145709183535 and145717430281 each failed only
the unchanged AC-14 HTTP test at line26:200 instead of504. Local full and
PR CI had passed on identical source. The test never acknowledged entry into
its closed match gate, while QuerySource checks cancellation before calling
that gate. Independent static review confirmed this admits legitimate early
completion, without establishing a production wait defect or the exact
interleaving in either hosted run. Its old fixed300ms success opener also did
not acknowledge that the second cancellation request had reached the handler.

The test-only correction keeps closed/entered state under the existing mutex
and condition variable, bounded-waits for entry, then preserves the strict
300ms timeout/504 oracle. A fresh held task acknowledges its concurrent cancel
as cancelled:true while incomplete before release; its20s wait must return200
and a subsequent GET must be completed or absent. False-wait/400 checks remain.
Production sources, API deadlines, retry policy and resource budgets are unchanged.

Initial real HTTP case passed0.430s (build63s). All50 zero-retry stress
iterations passed22.485s. The29-case shared by-query/task/reindex/stored-script
selection passed0.800s without retries. Deliberately skipping the production
cancellation wait failed the intended strict504 oracle with200 (exit100);
production source was then restored byte-identically and the29-case selection
passed. Independent actual-diff quality review found no blocking/minor issues.

Logs:/tmp/knn-task-entry-initial.log, /tmp/knn-task-entry-stress.log,
/tmp/knn-task-entry-skip-wait-plant.log, /tmp/knn-task-entry-related.log.
Full normal push, actual automatic review and hosted/main checks remain
pending. This is local evidence, not a shipped claim.
- AC-15: `a_listing_groups_by_nodes_by_default_flat_for_none_and_by_task_for_parents` in crates/node/tests/server/tasks_group_by.rs (seen red, 400 unrecognized parameter)
