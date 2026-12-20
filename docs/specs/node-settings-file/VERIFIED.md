# Node settings file: verified

Run on 2026-12-15 in a Linux sandbox: `cargo test -p oss-node --all-features --lib node_settings`, `python3 scripts/check-node-settings.py`, `python3 scripts/selftest-checks.py`.

- AC-1: `a_file_value_answers_under_its_environment_name`, `nested_and_flat_keys_give_the_same_settings`, `a_list_of_scalars_is_one_comma_joined_value`
- AC-2: `the_layers_answer_in_order`
- AC-3: `stocks_refusals_are_refused`, `both_spellings_of_e_are_read`
- AC-4: `a_docker_style_variable_acts_as_e_and_clashes_with_one`, `only_dotted_lower_case_names_with_a_value_pass`
- AC-5: `placeholders_resolve_in_every_layer_from_the_environment`, `a_default_may_hold_a_placeholder`, `an_unresolved_name_is_refused_naming_it_and_no_value`
- AC-6: `force_overrides_the_key_under_it`
- AC-7: `legacy_variables_are_warned_about_without_their_values`
- AC-8: `stock_names_and_addresses_fill_the_node_values`, `local_is_loopback_a_range_is_its_first_port_and_v6_is_bracketed`
- AC-9: `the_kubernetes_values_read_through_the_membership_keys`
- AC-10: `a_persisted_or_unknown_serverless_key_is_refused_and_a_foreign_one_ignored`, `a_key_set_and_never_read_is_reported_once_the_node_is_configured`
- AC-11: `what_stock_refuses_is_refused`
- AC-12: `a_node_starts_from_a_file_and_an_argument_alone`
- AC-13: `python3 scripts/check-node-settings.py` and the four planted cases in `scripts/selftest-checks.py`
- AC-14: `a_file_over_the_cap_is_refused_unread`, `a_file_deeper_than_the_cap_is_refused`, `what_stock_refuses_is_refused`
- AC-15: `a_settings_file_and_an_argument_turn_the_role_on`, `a_node_local_key_is_set_by_the_file_or_an_argument_under_its_own_key`, `no_state_setting_is_dynamic_so_only_the_file_sets_it`
- AC-16: `a_node_attribute_is_read_as_stock_sets_it` in crates/node/src/boot/persisted/node_settings/tests.rs
