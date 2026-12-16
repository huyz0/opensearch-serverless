# Verified: alerting-workflow-actions

- AC-1: `a_chained_trigger_sends_its_action_with_the_workflows_context_and_a_throttle_holds_the_next` and `an_unthrottled_chained_action_is_sent_on_every_run` in crates/node/tests/server/alerting_workflow_actions.rs.
- AC-2: `an_action_policy_of_deduped_waits_for_the_second_run_and_new_stops_after_the_first` in crates/node/tests/server/alerting_workflow_actions.rs.
- AC-3: `a_failed_chained_send_leaves_the_alert_in_error_and_it_is_sent_again` in crates/node/tests/server/alerting_workflow_actions.rs.
