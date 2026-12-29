# Verified: cluster-settings-registry

- AC-1: `a_value_a_registered_setting_refuses_is_400_and_writes_nothing` in crates/node/tests/it/cluster_routes.rs
- AC-2: `a_good_value_and_a_removal_of_a_registered_setting_pass_with_no_warning` in crates/node/tests/it/cluster_routes.rs
- AC-3: `a_key_nothing_reads_is_stored_with_a_warning_naming_it` in crates/node/tests/it/cluster_routes.rs
- AC-4: `the_shells_cluster_key_is_followed_and_wins_over_the_node_key` in crates/node/src/cluster_live.rs
- AC-5: `a_transient_setting_is_stored_as_persistent_with_a_warning` in crates/node/tests/it/cluster_routes.rs, and `a_transient_setting_is_stored_as_persistent_and_the_answer_warns` in crates/coordinator/tests/it/cluster_settings.rs
