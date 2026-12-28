# Verified: plugin-change-hint

- AC-1: `the_capability_parses_and_a_sandbox_or_native_plugin_may_hold_it_but_not_an_out_of_process_one` in crates/ext/tests/it/meta_topics.rs.
- AC-2: `a_name_is_short_plain_and_never_a_path` in crates/ext/tests/it/meta_topics.rs and `a_bad_name_is_refused_before_the_sink_and_without_the_grant_nothing_runs` in the same file.
- AC-3: `the_operations_reach_the_sink_with_the_plugin_and_the_name_and_cost_no_budget`, `every_other_operation_goes_to_the_backend_behind` in crates/ext/tests/it/meta_topics.rs and `each_capability_opens_exactly_its_operations` in crates/ext/tests/it/host.rs.
- AC-4: `a_peers_change_becomes_one_event_for_the_plugin_that_registered_the_topic` in crates/node/src/plugins/topics_tests.rs and `a_targeted_event_reaches_only_the_plugin_it_names_and_only_when_it_subscribed` in crates/node/tests/it/plugin_events.rs.
- AC-5: `a_plugin_may_hold_so_many_topics_and_a_second_registration_of_one_costs_nothing` and `the_node_holds_no_more_topics_than_the_hint_registry_does` in crates/node/src/plugins/topics_tests.rs.
- AC-6: `a_change_is_named_only_for_a_registered_topic_and_once_a_gap`, `what_waited_is_sent_once_when_the_gap_ends` and `the_gap_setting_has_the_floor_and_default_the_topics_hold` in crates/node/src/plugins/topics_tests.rs.
- AC-7: `topics_are_read_in_order_and_default_to_none`, `a_topic_needs_the_event_that_delivers_it_and_a_plain_unrepeated_name` and `a_plugin_names_at_most_eight_topics` in crates/ext/tests/it/meta_topics.rs, and `the_host_registers_the_declared_topics_and_the_route_names_one_changed` in crates/node/tests/it/plugin_topics.rs.
- AC-8: `the_host_registers_the_declared_topics_and_the_route_names_one_changed` and `a_topic_the_plugin_did_not_declare_or_a_plugin_that_is_not_there_is_not_found` in crates/node/tests/it/plugin_topics.rs.
- AC-9: `naming_a_plugin_topic_changed_needs_its_own_cluster_permission_and_only_by_post` in crates/node/src/security_authz/tests.rs.

Not covered here: a plugin of any tier calling the operations through its own adapter (the next slice, with the first plugin that adopts topics), and the idle and one-change request counts on a live cluster.
