# Verified: ingest `dissect`

- AC-1: `keys_and_delimiters_cut_the_line` in crates/coordinator/tests/it/ingest_dissect.rs
- AC-2: `consecutive_delimiters_make_empty_values_unless_padded` in crates/coordinator/tests/it/ingest_dissect.rs
- AC-3: `append_keys_join_in_order_with_the_separator` in crates/coordinator/tests/it/ingest_dissect.rs
- AC-4: `reference_keys_name_a_field_by_a_value` in crates/coordinator/tests/it/ingest_dissect.rs
- AC-5: `skipped_keys_are_read_and_dropped` in crates/coordinator/tests/it/ingest_dissect.rs
- AC-6: `a_pattern_java_refuses_is_refused_with_its_message` in crates/coordinator/tests/it/ingest_dissect.rs
- AC-7: `a_line_that_does_not_match_fails_naming_pattern_and_source` in crates/coordinator/tests/it/ingest_dissect.rs
- AC-8: `a_missing_null_or_non_string_field_fails_as_java_does` in crates/coordinator/tests/it/ingest_dissect.rs
- AC-9: `a_definition_missing_a_required_property_is_refused` in crates/coordinator/tests/it/ingest_dissect.rs
- AC-10: `a_pipeline_of_supported_processors_is_accepted` in crates/coordinator/tests/it/pipeline_admin.rs
