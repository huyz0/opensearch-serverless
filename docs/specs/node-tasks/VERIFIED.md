# Tasks for by-query and reindex: verified

Run 2026-11-27 in a Linux cloud sandbox (emulator store, so numbers are provisional). Coverage and mutants were not run in the sandbox.

- AC-1: `a_background_request_answers_a_task_that_finishes_with_the_synchronous_counts` and `update_by_query_and_reindex_run_as_tasks_too` in crates/node/tests/server/tasks_route.rs
- AC-2: `a_background_request_answers_a_task_that_finishes_with_the_synchronous_counts` in crates/node/tests/server/tasks_route.rs and `the_listing_has_running_tasks_only_and_filters_by_action` in crates/node/src/by_query/tasks/tests.rs
- AC-3: `cancel_stops_a_running_task_and_a_finished_one_is_not_found` in crates/node/tests/server/tasks_route.rs
- AC-4: `a_failing_task_has_an_error_and_a_refusal_stays_synchronous` in crates/node/tests/server/tasks_route.rs
- AC-5: `the_thirty_third_running_task_is_refused` in crates/node/tests/server/tasks_route.rs, `the_running_and_kept_bounds_hold`, `a_finished_task_expires_and_the_budget_bounds_a_start` and `an_entry_over_its_bound_drops_failures_and_truncates_text` in crates/node/src/by_query/tasks/tests.rs
- AC-6: `a_thread_that_ends_without_a_result_frees_its_slot` and `ids_start_at_the_start_time_and_name_their_node` in crates/node/src/by_query/tasks/tests.rs
- AC-7: `another_nodes_or_a_malformed_id_is_refused` in crates/node/tests/server/tasks_route.rs and the request count in `a_background_request_answers_a_task_that_finishes_with_the_synchronous_counts`
- AC-9: `another_nodes_task_is_read_and_cancelled_through_it` and `a_node_that_cannot_be_reached_is_not_found` in crates/node/tests/server/tasks_forward.rs, and `a_request_is_a_flag_and_a_number_and_refuses_every_cut` and `an_answer_is_a_status_and_a_body_and_refuses_every_cut` in crates/transport/tests/wire/tasks.rs
- AC-8: `the_compatibility_notes_record_each_difference` in crates/node/src/by_query/tasks/tests.rs
- AC-10: `a_wait_for_completion_read_answers_when_the_task_ends_and_504s_at_its_timeout` in crates/node/tests/server/tasks_route.rs and `a_wait_answers_when_the_task_has_ended_and_not_before`, `a_wait_past_its_deadline_is_a_504_timeout_exception_naming_the_task`, `a_refusal_is_answered_at_once_but_a_503_is_retried_until_the_deadline`, `the_timeout_is_clamped_to_the_node_maximum_and_a_slot_is_released_on_every_exit` in crates/node/src/by_query/tasks_wait_tests.rs
- AC-11: `a_running_task_shows_its_counts_so_far_and_a_listing_shows_them_only_when_detailed` in crates/node/src/by_query/tasks/tests.rs and `a_running_task_has_a_status_that_the_finished_read_keeps` in crates/node/tests/server/tasks_route.rs
- AC-12: `a_listing_and_a_cancel_describe_the_node_from_its_lease_or_fall_back_to_its_id` in crates/node/src/by_query/tasks/tests.rs
- AC-13: `a_by_query_task_is_its_submitters_while_running_and_when_finished` and `a_call_to_a_peer_names_the_user_who_asked` in crates/node/tests/server/tasks_route.rs, `a_peer_call_reaches_an_owned_task_only_as_its_owner` in crates/node/src/by_query/tasks/owner_tests.rs
- AC-14: `a_cancel_that_waits_answers_once_the_task_has_ended_and_times_out_while_it_runs` in crates/node/tests/server/tasks_cancel_wait.rs (seen red, 400 unrecognized parameters)

## Cancellation-wait fixture readiness, 2026-12-05

Hosted code CI for [#1712](https://github.com/huyz0/opensearch-serverless/actions/runs/47519917599/job/145673724625) failed the first AC-14 assertion: 200 instead of the expected 504. The cancelled task in that response is the original cancellation snapshot, as AC-14 requires; it does not assert that the task is still running when the response arrives. Worker entry was not traced in that run, so its exact scheduling order cannot be reconstructed.

The task implementation and fixture were byte-identical at base `d32a6ddd`, PR head `bc4d6e2c`, hosted merge `6e379aa6` and current-main `74082bca`. Thirty isolated no-retry runs passed at both the base and hosted merge. A controlled ordering probe then delayed worker activation by 100 ms, without changing cancellation logic or its 300 ms deadline. At the base, hosted merge and current main, cancellation reached the task before work began; work ended without reaching the closed search gate, and the API correctly answered 200. The old fixture failed at 200 versus 504 in all three. A fresh GET in a separate capture confirmed `completed:true` while that gate remained closed. This demonstrates the fixture race; the unmodified hosted run did not retain a worker-entry trace or establish a failure rate.

The fixture now acknowledges actual search-gate entry under the same mutex used to block the walk. The test waits for that acknowledgement, bounded by ten seconds, before cancelling. Closing a gate alone is documented as insufficient to observe entry. No startup sleep is retained. The original 300 ms timeout, 20-second completion bound, release timing, response assertions and final completed-task check remain unchanged; no production code, task-cancellation behavior, request/byte budget, capability, coverage floor or gate changes.

The corrected fixture passed the same delayed-worker probe. A separately planted production regression that omitted the cancellation wait failed both the old and corrected callers at 200 versus 504. All diagnostic production and fixture edits were restored before normal checks. The contributor command below passed selected lint and 15 task tests (1100 unselected); a subsequent 100-iteration no-retry run of AC-14 passed in a 71.472-second nextest span. These are focused feedback, not a claim of faster successful execution or full qualification.

```bash
python3 scripts/dev-check.py --quick -p oss-node --test server --filter tasks_
cargo nextest run --profile ci --locked --all-features -p oss-node --test server \
  --no-tests fail --test-threads 1 --retries 0 --stress-count 100 \
  -E 'test(tasks_cancel_wait::)'
```

These Linux shared-Cloud emulator observations are provisional. Final local and hosted gates and independent review apply to the final relevant revision; previous green results are not reused. The failed #1712 attempt is retained separately from any later qualification. No cold-setup, cross-platform or suite-wide speedup is established.
