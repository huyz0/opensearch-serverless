# Verified: sql-parameters

- AC-1: `a_placeholder_is_the_literal_it_binds`, `a_value_is_data_and_never_text_of_the_statement` and `entries_are_typed_as_the_plugin_types_them` in crates/query/tests/it/sql_params.rs.
- AC-2: `more_placeholders_than_values_is_the_plugins_500_and_extra_values_are_ignored` in crates/query/tests/it/sql_params.rs.
- AC-3: `entries_are_typed_as_the_plugin_types_them` in crates/query/tests/it/sql_params.rs and `parameters_bind_into_the_search_and_refusals_run_no_search` in crates/node/tests/server/sql_parameters.rs.
- AC-4: `a_cursor_keeps_the_parameters_of_its_statement` in crates/node/tests/server/sql_parameters.rs.
- AC-5: `bound_values_count_against_the_token_bound` in crates/query/tests/it/sql_params.rs.
