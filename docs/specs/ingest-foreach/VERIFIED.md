# Verified: ingest `foreach`

- AC-1: `each_element_is_rewritten_through_the_value_field` in crates/coordinator/tests/it/ingest_foreach.rs
- AC-2: `the_working_value_field_never_stays_in_the_document` in crates/coordinator/tests/it/ingest_foreach.rs
- AC-3: `an_inner_failure_fails_the_processor_with_its_message` in crates/coordinator/tests/it/ingest_foreach.rs
- AC-4: `foreach_nests_and_each_level_sees_its_own_value` in crates/coordinator/tests/it/ingest_foreach.rs
- AC-5: `a_missing_null_or_non_list_field_fails_as_java_does` in crates/coordinator/tests/it/ingest_foreach.rs
- AC-6: `a_definition_java_refuses_is_refused` in crates/coordinator/tests/it/ingest_foreach.rs
- AC-7: `a_pipeline_of_supported_processors_is_accepted` in crates/coordinator/tests/it/pipeline_admin.rs
