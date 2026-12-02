# Verified: `combined_fields`

- AC-1: `every_parameter_is_read_with_opensearch_s_defaults` and `what_the_constructing_parser_refuses_is_refused_with_its_message` in crates/reader/src/dsl/queries/combined_fields_tests.rs
- AC-2: `each_term_is_one_combined_query_over_the_resolved_fields` and `synonyms_are_each_their_own_combined_query_under_the_operator` in crates/reader/src/dsl/queries/combined_fields_tests.rs
- AC-3: `fields_must_be_text_share_an_analyzer_and_weigh_at_least_one`, `a_field_listed_twice_keeps_java_s_weight_and_patterns_skip_geo_points` and `terms_times_fields_past_the_clause_limit_are_refused` in crates/reader/src/dsl/queries/combined_fields_tests.rs
- AC-4: `a_search_scores_the_fields_as_one` and `highlighting_a_combined_fields_query_is_refused` in crates/reader/src/dsl/queries/combined_fields_search_tests.rs
