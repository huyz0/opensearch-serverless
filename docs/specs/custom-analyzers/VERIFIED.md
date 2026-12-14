# Verified: custom analyzers from `index.analysis`

- AC-1: `a_defined_analyzer_indexes_and_matches_with_the_same_terms` in crates/node/tests/server/boot_custom_analyzers.rs
- AC-1: `a_custom_chain_of_filters_runs_in_order` in crates/doc/src/lucene/custom/tests.rs
- AC-2: `a_defined_analyzer_indexes_and_matches_with_the_same_terms` in crates/node/tests/server/boot_custom_analyzers.rs
- AC-3: `a_descriptor_and_a_create_read_alike` in crates/doc/src/lucene/custom/tests.rs
- AC-4: `what_an_index_cannot_build_is_refused_at_create` in crates/node/tests/server/boot_custom_analyzers.rs
- AC-4: `what_the_node_cannot_build_is_refused_by_name` in crates/doc/src/lucene/custom/tests.rs
- AC-5: `analysis_settings_are_final_after_create` in crates/node/tests/server/boot_custom_analyzers.rs
- AC-6: `pins_are_left_to_the_extension_tier_and_limits_hold` in crates/doc/src/lucene/custom/tests.rs
- AC-7: `analyze_runs_an_index_analyzer_by_name` in crates/node/tests/server/boot_custom_analyzers.rs
- AC-8: `analyze_builds_an_inline_chain` in crates/node/tests/server/boot_custom_analyzers.rs
- AC-8: `analyze_inline_bounds_are_exact` in crates/node/tests/server/boot_custom_analyzers.rs
- AC-9: `a_search_analyzer_reads_a_query_apart_from_the_index_analyzer` in crates/node/tests/server/boot_custom_analyzers.rs
- AC-9: `analyzers_pin_or_mark_a_field_only_when_they_differ_from_standard` in crates/reader/src/mapping_tests.rs
- AC-10: `word_delimiter_splits_and_protects`, `list_filters_read_their_inline_lists`, `stemmers_and_snowball_stem_by_language` in crates/doc/src/lucene/custom/tests_components.rs
- AC-10: `a_list_filter_without_its_list_and_unreadable_parameters_are_refused` in crates/doc/src/lucene/custom/tests_components.rs
- AC-11: `synonyms_expand_after_a_plain_chain`, `a_synonym_filter_that_this_node_cannot_read_as_opensearch_does_is_refused` in crates/doc/src/lucene/custom/tests_components.rs
- AC-11: `a_synonym_analyzer_matches_through_its_rules` in crates/node/tests/server/boot_custom_analyzers.rs
- AC-11: `synonym_options_and_graph_positions_are_read`, `synonym_settings_are_checked_even_when_no_analyzer_uses_the_filter`, `synonym_rules_are_bounded_by_what_they_expand_to`, `a_synonym_after_a_parameterised_tokenizer_is_refused` in crates/doc/src/lucene/custom/tests_components.rs
