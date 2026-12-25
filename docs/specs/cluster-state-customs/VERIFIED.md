# Stock cluster-state customs: verified

First PR (core customs without nested named values) and second (snapshots, persistent tasks), 2026-12-24.

- AC-1: `every_recorded_custom_round_trips_and_its_diffs_apply`.
- AC-2: `every_recorded_custom_round_trips_and_its_diffs_apply`.
- AC-3: `every_name_a_stock_node_knows_is_decoded_or_refused_with_a_reason`, `every_decoded_custom_has_recorded_bytes`, `every_codec_registers_once`.
- AC-4: `a_refused_custom_is_refused_by_name_and_never_decoded`, `the_stub_refuses_every_custom_by_name`.
- AC-5: `every_truncation_of_a_recorded_custom_is_an_error`, `every_corruption_of_a_recorded_custom_is_an_error_or_another_value`.
- AC-6: `a_diff_that_removes_more_than_there_are_is_refused`, `a_diff_drops_the_oldest_and_appends`.
- AC-7: `scripts/check-port-map.py` prints `check-port-map: ok`.
- AC-8: `decoded_fields_are_the_values_the_node_was_given`, `snapshots_and_tasks_decode_to_the_values_the_node_was_given`, `templates_and_data_streams_decode_to_the_values_the_node_was_given`, `replication_customs_decode_to_the_values_the_plugin_was_given`, `security_and_knn_customs_decode_to_the_values_the_plugins_were_given`.
- AC-9: `every_task_params_and_state_a_stock_node_knows_is_decoded`, `params_and_states_no_codec_reads_are_refused_by_name`, `states_a_task_cannot_be_in_are_refused`, `plain_states_round_trip_and_tasks_nested_too_deep_are_refused`.
- AC-12: `an_instant_java_would_refuse_or_normalise_is_refused`, `a_config_type_out_of_range_or_a_config_twice_is_refused`, `a_set_compares_without_order`, `a_blocked_models_diff_adds_and_removes_and_refuses_removing_too_many`, `an_id_listed_twice_is_refused`.
- AC-11: `a_follower_entry_diff_is_refused`, `a_bulk_task_diff_is_the_value_after_and_needs_the_same_custom`.
- AC-10: `a_context_and_a_timestamp_field_round_trip`, `an_alias_named_twice_is_refused`, `a_flagged_null_meta_is_refused`.
