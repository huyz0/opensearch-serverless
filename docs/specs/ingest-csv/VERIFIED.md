# Verified: ingest `csv`

- AC-1: `fields_are_cut_quoted_and_unescaped` in crates/coordinator/tests/it/ingest_csv.rs
- AC-2: `empty_fields_are_skipped_or_filled` in crates/coordinator/tests/it/ingest_csv.rs
- AC-3: `trim_and_custom_quote_and_separator_read_as_java_does` in crates/coordinator/tests/it/ingest_csv.rs
- AC-4: `a_malformed_line_fails_with_javas_message_and_index` in crates/coordinator/tests/it/ingest_csv.rs
- AC-5: `a_missing_null_or_non_string_field_fails_as_java_does` in crates/coordinator/tests/it/ingest_csv.rs
- AC-6: `a_definition_java_refuses_or_this_node_cannot_run_is_refused` in crates/coordinator/tests/it/ingest_csv.rs
- AC-7: `a_pipeline_of_supported_processors_is_accepted` in crates/coordinator/tests/it/pipeline_admin.rs
