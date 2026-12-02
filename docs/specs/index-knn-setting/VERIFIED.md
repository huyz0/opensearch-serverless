# Verified: index-knn-setting

- AC-1: `index_knn_true_is_accepted_at_create_and_kept_in_the_descriptor` in crates/node/tests/server/index_route/knn_setting.rs
- AC-2: `index_knn_false_refuses_a_method_with_the_plugins_words` in crates/node/tests/server/index_route/knn_setting.rs
- AC-3: `index_knn_that_is_no_boolean_is_refused` in crates/node/tests/server/index_route/knn_setting.rs
- AC-4: `a_settings_update_refuses_index_knn_and_changes_nothing` in crates/node/tests/server/index_route/knn_setting.rs
