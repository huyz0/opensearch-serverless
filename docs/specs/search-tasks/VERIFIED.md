# Verified: search tasks

- AC-1: `a_running_search_is_listed_read_and_gone_when_it_ends` in crates/node/src/by_query/tasks/searches_tests.rs and `a_slow_search_is_listed_and_a_cancel_by_id_fails_it` in crates/node/tests/server/boot_search_tasks.rs
- AC-2: `a_cancel_by_id_cancels_the_search_once_for_its_owner` in crates/node/src/by_query/tasks/searches_tests.rs and `a_slow_search_is_listed_and_a_cancel_by_id_fails_it` in crates/node/tests/server/boot_search_tasks.rs
- AC-3: `a_cancel_by_action_takes_every_search_of_the_caller_and_nothing_else` and `a_cancel_of_more_searches_than_the_reply_names_cancels_them_all` in crates/node/src/by_query/tasks/searches_tests.rs and `a_cancel_by_action_reaches_every_running_search` in crates/node/tests/server/boot_search_tasks.rs
- AC-4: `a_search_number_never_equals_a_by_query_number` in crates/node/src/by_query/tasks/searches_tests.rs
- AC-5: `only_the_owner_sees_and_cancels_a_search` in crates/node/src/insights_live_tests.rs and `a_listing_names_only_the_searches_the_viewer_may_see` in crates/node/src/by_query/tasks/searches_tests.rs
- AC-6: `a_peers_search_is_listed_read_and_cancelled_through_its_node` in crates/node/tests/server/tasks_forward_search.rs
- AC-7: `the_sweep_cancels_a_search_whose_client_closed_and_no_other` in crates/node/src/insights_live_tests.rs, `a_search_whose_client_disconnects_is_cancelled_and_counted` and `with_the_switch_off_a_client_that_goes_leaves_its_search_running` in crates/node/tests/server/boot_search_tasks.rs
- AC-8: `a_slow_search_is_listed_and_a_cancel_by_id_fails_it` and `a_search_whose_client_disconnects_is_cancelled_and_counted` in crates/node/tests/server/boot_search_tasks.rs
- AC-9: `a_request_whose_body_was_sent_does_not_look_closed_while_it_waits` and `a_stream_the_client_resets_closes_the_connection_to_the_node` in crates/edge/tests/it/h2c_disconnect.rs (the reset test seen red with the reset arm removed)
- AC-10: `a_check_never_makes_a_concurrent_blocking_read_return_at_once` in crates/rest/src/peer.rs
- AC-11: `the_nodes_settings_form_a_valid_registry` in crates/node (registry check) and the boot test that sets both settings
- AC-12: `a_msearch_is_one_task_of_its_own_action` in crates/node/src/insights_live_tests.rs; `an_msearch_is_one_task_and_a_cancel_fails_its_items` in crates/node/tests/server/boot_search_tasks.rs (items fail after a cancel); `a_one_shard_search_cancelled_while_its_shard_runs_fails` in the same file (the in-shard check)
