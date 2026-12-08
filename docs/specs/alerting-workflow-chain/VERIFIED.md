# Verified: alerting-workflow-chain

- AC-1: `a_chain_the_node_does_not_serve_is_refused_when_the_workflow_is_put` in crates/node/tests/server/alerting_workflow_chain.rs (the stored shape); `the_stock_chain_recording_replays_its_puts_with_only_the_listed_gaps` in the same file.
- AC-2: `the_stock_chain_recording_replays_its_puts_with_only_the_listed_gaps` in crates/node/tests/server/alerting_workflow_chain.rs (steps 17 to 21).
- AC-3: `a_chain_the_node_does_not_serve_is_refused_when_the_workflow_is_put` in crates/node/tests/server/alerting_workflow_chain.rs.
- AC-4: `a_chained_delegate_keeps_only_the_documents_its_source_matched` and `a_source_with_no_matches_in_an_index_leaves_that_index_alone` in crates/node/tests/server/alerting_workflow_chain.rs.
- AC-5: `the_stock_chain_recording_replays_its_puts_with_only_the_listed_gaps`, gaps 22 and 24.
- AC-6: `a_chain_runs_through_three_delegates_and_in_a_dry_run`, `narrowing_comes_before_the_cut_of_a_run_that_matched_too_many` and `a_monitor_edited_since_the_put_refuses_the_run_before_anything_runs` in crates/node/tests/server/alerting_workflow_chain.rs.
