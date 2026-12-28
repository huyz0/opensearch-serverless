# Verified: alerting-workflows

- AC-1: `the_stock_workflow_recording_replays_with_only_the_listed_gaps` in crates/node/tests/server/alerting_workflow_stock.rs (steps 3 to 25); `a_workflow_needs_monitor_delegates_and_pins_them_against_deletion` in crates/meta/tests/it/descriptors/monitors.rs.
- AC-2: the same replay (steps 26, 43 to 51) and `a_workflow_needs_monitor_delegates_and_pins_them_against_deletion`.
- AC-3: `the_stock_workflow_recording_replays_with_only_the_listed_gaps` in crates/node/tests/server/alerting_workflow_stock.rs (steps 47 to 51; the order is the gap).
- AC-4: the same replay (steps 27 to 37, 52 to 87); `operators_group_and_negate_over_the_delegates_that_triggered` in crates/node/src/alerting_route/workflow_expr.rs.
- AC-5: `the_stock_workflow_recording_replays_with_only_the_listed_gaps` in crates/node/tests/server/alerting_workflow_stock.rs (steps 28 to 33).
- AC-6: `the_stock_workflow_recording_replays_with_only_the_listed_gaps` in crates/node/tests/server/alerting_workflow_stock.rs (steps 38 to 42).
- AC-7: `the_stock_workflow_recording_replays_with_only_the_listed_gaps` in crates/node/tests/server/alerting_workflow_stock.rs (steps 31, 33, 41, 49).
- AC-8: `an_enabled_workflow_runs_once_a_slot_and_records_its_chained_alert` in crates/node/tests/server/alerting_run.rs, three nodes: one runs the slot and the chained alert is listed by `workflowIds`.
- AC-9: `the_stock_workflow_recording_replays_with_only_the_listed_gaps`, gaps 47 and 51.
