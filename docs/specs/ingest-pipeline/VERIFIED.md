# Verified: ingest `pipeline`

- AC-1: `the_named_pipeline_runs_over_the_same_document_in_place` in crates/coordinator/tests/it/ingest_pipeline.rs
- AC-2: `a_missing_pipeline_fails_as_the_server_does` in crates/coordinator/tests/it/ingest_pipeline.rs
- AC-3: `a_pipeline_that_calls_itself_or_loops_is_a_cycle` in crates/coordinator/tests/it/ingest_pipeline.rs
- AC-4: `nesting_is_bounded_at_thirty_two` in crates/coordinator/tests/it/ingest_pipeline.rs
- AC-5: `failures_are_handled_where_they_happen` in crates/coordinator/tests/it/ingest_pipeline.rs
- AC-6: `a_definition_the_server_refuses_is_refused` in crates/coordinator/tests/it/ingest_pipeline.rs
- AC-7: `a_pipeline_of_supported_processors_is_accepted` in crates/coordinator/tests/it/pipeline_admin.rs
