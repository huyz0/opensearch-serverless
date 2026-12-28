# Verified: ingest `drop`

- AC-1: `a_dropped_document_ends_the_run_with_no_later_processor_and_no_on_failure` in crates/coordinator/tests/it/ingest_drop.rs
- AC-2: `a_drop_in_a_called_pipeline_or_a_handler_or_a_foreach_drops_the_document` in crates/coordinator/tests/it/ingest_drop.rs
- AC-3: `drop_takes_no_option_but_the_common_ones` in crates/coordinator/tests/it/ingest_drop.rs
- AC-4: `a_drop_with_an_if_drops_only_the_documents_the_condition_picks` in crates/coordinator/tests/it/ingest_if.rs
- AC-5: `a_dropped_item_answers_noop_at_version_minus_three_and_is_not_applied` in crates/writer/tests/it/bulk_ingest.rs
- AC-6: `a_dropped_document_is_a_noop_item_is_not_stored_and_simulates_as_null` in crates/node/tests/server/pipeline_assemble.rs
