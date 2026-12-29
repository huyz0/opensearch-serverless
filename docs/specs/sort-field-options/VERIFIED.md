# Verified: a field sort's missing, mode, unmapped_type and numeric_type

- AC-1: `discover_s_sort_names_an_unmapped_type`, `every_option_is_read` and `bad_values_fail_as_object_parser_fails_them` in crates/search/src/dsl/sort_options_tests.rs; `malformed_sorts_fail_as_opensearch_does` in crates/search/src/dsl/sort.rs
- AC-2: `an_unmapped_field_sorts_as_its_unmapped_type_with_every_value_missing` in crates/search/src/search_sort_tests.rs
- AC-3: `the_mode_picks_a_value_and_defaults_by_the_order` in crates/search/src/search_sort_tests.rs
- AC-4: `a_missing_value_sorts_first_last_or_as_the_value_given` in crates/search/src/search_sort_tests.rs; `missing_first_and_the_default_mode_hold_across_shards` in crates/node/tests/it/sort_missing_first.rs
- AC-5: `a_numeric_type_casts_the_values_where_it_can` in crates/search/src/search_sort_tests.rs
- AC-6: `discover_s_sort_on_an_unmapped_timestamp_is_answered` and `missing_mode_and_numeric_type_change_the_sort_values` in crates/node/tests/it/search_sort_options.rs
