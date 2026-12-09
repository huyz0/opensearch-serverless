# Verified: ingest `grok`

Run on 2026-12-09 in a Linux sandbox: `cargo test -p oss-coordinator --test it ingest_grok`, 15 passed. The expected bodies are read from the `libs/grok` and `GrokProcessor` sources; no stock node was run. The tests were not run red first: before this change a pipeline holding `grok` was refused at store time, which two old tests (`pipeline_admin`, `pipeline_simulate`) pinned and now pin with `dissect`.

- AC-1: `named_captures_are_written_as_strings_and_unnamed_ones_are_not` in crates/coordinator/tests/it/ingest_grok.rs
- AC-2: `a_type_converts_the_capture_and_a_bad_number_fails_the_document` in crates/coordinator/tests/it/ingest_grok.rs
- AC-3: `the_first_pattern_that_matches_wins_and_none_fails` in crates/coordinator/tests/it/ingest_grok.rs
- AC-4: `a_definition_adds_a_pattern_and_replaces_a_built_in_one` in crates/coordinator/tests/it/ingest_grok.rs
- AC-5: `nested_patterns_keep_their_captures_and_dotted_names_make_objects` in crates/coordinator/tests/it/ingest_grok.rs
- AC-6: `a_group_that_did_not_match_writes_nothing_and_a_repeated_name_takes_the_first_match` in crates/coordinator/tests/it/ingest_grok.rs
- AC-7: `a_missing_field_null_or_a_non_string_fails_unless_ignore_missing_skips_it` in crates/coordinator/tests/it/ingest_grok.rs
- AC-8: `bad_definitions_are_refused_with_the_library_messages` in crates/coordinator/tests/it/ingest_grok.rs
- AC-9: `options_this_node_does_not_run_are_refused` in crates/coordinator/tests/it/ingest_grok.rs
- AC-10: `a_pattern_that_backtracks_without_end_fails_the_document_rather_than_hanging` in crates/coordinator/tests/it/ingest_grok.rs
- AC-11: `lookbehind_and_atomic_groups_run_as_the_library_does` in crates/coordinator/tests/it/ingest_grok.rs
- AC-12: `an_expansion_over_its_size_is_refused` in crates/coordinator/tests/it/ingest_grok.rs
- AC-13: `a_field_named_by_two_captures_holds_a_list` in crates/coordinator/tests/it/ingest_grok.rs
- AC-14: `matching_work_is_bounded_unanchored_and_by_text_size` in crates/coordinator/tests/it/ingest_grok.rs
- AC-15: `text_with_multibyte_characters_is_captured_whole_and_leftmost_alternative_wins` in crates/coordinator/tests/it/ingest_grok.rs
