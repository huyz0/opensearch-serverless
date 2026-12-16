# Verified: ingest `gsub` and `urldecode`

- AC-1: `gsub_replaces_every_match_and_reads_groups_as_java_does` in crates/coordinator/tests/it/ingest_gsub.rs
- AC-2: `a_replacement_fault_is_raised_when_a_match_is_replaced` in crates/coordinator/tests/it/ingest_gsub.rs
- AC-3: `gsub_refuses_a_pattern_java_would_run_differently` in crates/coordinator/tests/it/ingest_gsub.rs
- AC-4: `urldecode_decodes_plus_percent_and_utf8` in crates/coordinator/tests/it/ingest_gsub.rs
- AC-5: `both_fail_a_missing_or_non_string_field_and_are_listed` in crates/coordinator/tests/it/ingest_gsub.rs
