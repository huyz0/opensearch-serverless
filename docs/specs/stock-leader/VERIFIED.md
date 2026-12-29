# Stock cluster leader, slice 1: verified

2026-12-29, on the branch of its PR. `cargo test -p oss-stock-leader`: 16 passed, one `it` binary. `cargo llvm-cov -p oss-stock-leader`: 98.8% of lines. `cargo mutants -p oss-stock-leader`: 71 mutants, none missed (missed at first: `is_empty` always true, and an expired run's place kept by its key; tests now assert both). `scripts/tree-checks.sh`: exit 0.

- AC-1: `runs_come_up_by_priority_then_submission_and_take_every_task_of_their_key`, `runs_taken_with_their_key_leave_no_trace_behind`, `a_submission_gets_ids_in_order_and_an_empty_one_is_refused` in crates/stock-leader/tests/it/tasks.rs.
- AC-2: `the_queue_refuses_a_submission_past_its_bound_whole` in crates/stock-leader/tests/it/tasks.rs, `a_full_queue_refuses_through_the_service` in crates/stock-leader/tests/it/service.rs.
- AC-3: `a_submission_expires_with_its_tasks_and_leaves_the_rest_of_its_key`, `a_task_taken_by_a_batch_never_expires`, `draining_removes_every_task_in_submission_order` in crates/stock-leader/tests/it/tasks.rs.
- AC-4: `pending_lists_the_executing_batch_then_runs_by_priority`, `the_next_deadline_is_the_earliest_queued_time_out`, `priorities_have_the_java_names_and_bytes` in crates/stock-leader/tests/it/tasks.rs.
- AC-5: `a_batch_that_changes_nothing_ends_at_once_with_each_outcome`, `a_changed_state_is_patched_published_and_its_tasks_wait_for_the_commit`, `routing_moves_its_own_version_and_a_failed_publication_fails_the_tasks_it_carried` in crates/stock-leader/tests/it/service.rs.
- AC-6: `a_node_not_leading_runs_nothing_and_stepping_down_fails_the_queue`, `queued_tasks_time_out_with_their_time_out` in crates/stock-leader/tests/it/service.rs.
- AC-7: `scripts/check-layering.py` ok (in tree-checks); coverage above.

A code review (subagent) found two blocking issues, both fixed: refused tasks waited for the commit and a failed commit overwrote their failure (now told at once, as `notifyFailedTasks`); runs whose tasks an earlier batch took stayed in the queue unbounded (now removed with their key's batch).
