# Verification

- AC-1: `task_delete_relays_to_the_owner_and_returns_the_stock_envelopes` checks the 200 acknowledgement, removal, later 404, and invalid parameter and id. A disposable stock 3.10.0 task returned the same acknowledgement after completion and a 404 after deletion.
- AC-2: `task_delete_frees_only_a_completed_result_with_the_same_owner` checks running-task refusal, owner isolation, and release of the result reservation. `task_delete_relays_to_the_owner_and_returns_the_stock_envelopes` checks the 409 from the actual signed transport door and the later completed result.
- AC-3: `task_delete_uses_the_tasks_delete_action` checks the action and the existing GET authorization. `task_delete_relays_to_the_owner_and_returns_the_stock_envelopes` checks forwarding to the live owner and the 404 with a cause for an unavailable owner. The writer-only package compiled with the additive action.
- AC-4: `task_delete_relays_to_the_owner_and_returns_the_stock_envelopes` checks unchanged store counters on both nodes. `task_delete_frees_only_a_completed_result_with_the_same_owner` checks release within the registry's existing task lifecycle.

The socket regression keeps filter_path on an ordinary 404 document body. The two-node task test checks unfiltered 409 and 404 exception bodies, signed number bounds and missing task IDs. The registry test denies deletion of ownerless scheduled tasks.
