# Verified: `intervals`

- AC-1: `every_rule_is_read_with_opensearch_s_defaults`, `the_outer_object_is_refused_with_interval_query_builder_s_messages` and `a_rule_is_refused_with_its_constructing_parser_s_messages` in crates/reader/src/dsl/queries/intervals_tests.rs
- AC-2: `a_match_rule_is_the_analysed_text_in_its_mode`, `any_of_all_of_and_filters_combine_as_java_does` and `too_many_disjunctions_for_an_ordered_phrase_are_refused` in crates/reader/src/dsl/queries/intervals_tests.rs
- AC-3: `unmapped_fields_match_nothing_and_other_types_are_refused` in crates/reader/src/dsl/queries/intervals_tests.rs
- AC-4: `rules_find_the_documents_whose_words_are_so_arranged` and `highlighting_an_intervals_query_is_refused` in crates/reader/src/dsl/queries/intervals_search_tests.rs
