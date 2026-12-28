# Verified: ingest `if`

- AC-1: `an_if_is_refused_while_scripts_are_off_then_picks_the_documents_a_processor_runs_on` in crates/coordinator/tests/it/ingest_if.rs
- AC-2: `a_false_if_skips_the_processor_and_its_on_failure_and_a_throw_is_that_processors_failure` in crates/coordinator/tests/it/ingest_if.rs
- AC-3: `an_if_that_does_not_compile_or_answer_a_boolean_is_refused_or_fails_the_document` in crates/coordinator/tests/it/ingest_if.rs
- AC-4: `an_if_works_inside_nested_processors_and_foreach` in crates/coordinator/tests/it/ingest_if.rs
