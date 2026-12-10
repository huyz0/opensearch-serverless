# Verified: ingest `kv`

- AC-1: `pairs_become_fields_and_a_repeated_key_becomes_a_list` in crates/coordinator/tests/it/ingest_kv.rs
- AC-2: `target_prefix_include_and_exclude_shape_the_keys` in crates/coordinator/tests/it/ingest_kv.rs
- AC-3: `trim_and_brackets_read_as_java_regex_replacement_does` in crates/coordinator/tests/it/ingest_kv.rs
- AC-4: `a_missing_null_or_malformed_field_fails_as_java_does` in crates/coordinator/tests/it/ingest_kv.rs
- AC-5: `a_definition_this_node_would_run_differently_is_refused` in crates/coordinator/tests/it/ingest_kv.rs
- AC-6: `a_pipeline_of_supported_processors_is_accepted` in crates/coordinator/tests/it/pipeline_admin.rs
