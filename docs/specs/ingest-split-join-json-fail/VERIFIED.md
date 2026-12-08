# Verified: ingest `split`, `join`, `json` and `fail`

Run on 2026-12-08 in a Linux sandbox: `cargo test -p oss-coordinator --all-features --test it ingest` (24 passed). The six tests were seen red before the processors existed (each pipeline was refused at store time).

- AC-1: `split_cuts_a_string_on_a_regex_and_drops_trailing_empties_unless_asked` in crates/coordinator/tests/it/ingest_strings.rs
- AC-1b: `split_edge_cases_follow_java` in crates/coordinator/tests/it/ingest_strings.rs
- AC-2: `split_reports_a_missing_or_non_string_field_as_stock_does` in crates/coordinator/tests/it/ingest_strings.rs
- AC-3: `a_separator_that_can_match_nothing_or_is_not_a_regex_is_refused_at_compile` in crates/coordinator/tests/it/ingest_strings.rs
- AC-4: `join_writes_a_list_as_one_string` in crates/coordinator/tests/it/ingest_strings.rs
- AC-5: `json_parses_a_string_into_a_value_or_into_the_root` in crates/coordinator/tests/it/ingest_strings.rs
- AC-6: `fail_stops_the_document_with_its_message_unless_handled` in crates/coordinator/tests/it/ingest_strings.rs
