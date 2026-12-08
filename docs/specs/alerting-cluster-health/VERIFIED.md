# Verified: alerting-cluster-health

- AC-1: `a_cluster_health_input_runs_and_hands_the_health_to_the_trigger` in crates/node/tests/server/alerting_cluster_health.rs.
- AC-2: `a_cluster_health_input_runs_and_hands_the_health_to_the_trigger` in crates/node/tests/server/alerting_cluster_health.rs; through the assembled node's health source, `the_settings_and_cat_routes_are_always_served_and_health_once_a_source_is_given` in crates/node/tests/server/cluster_assemble.rs.
- AC-3: `other_cluster_metrics_and_an_index_path_stay_refused` in crates/node/tests/server/alerting_cluster_health.rs.
- AC-3 (types, text): `only_a_query_level_monitor_takes_the_input_and_a_path_parameter_must_be_text` in crates/node/tests/server/alerting_cluster_health.rs.
- AC-5: `a_source_that_cannot_answer_is_a_503_not_a_refusal` in crates/node/tests/server/alerting_cluster_health.rs.
- AC-4: `a_node_without_a_health_source_refuses_the_input_when_it_runs` in crates/node/tests/server/alerting_cluster_health.rs.
