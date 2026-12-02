# Verified: `wrapper` and `terms_set`

- AC-1: `a_wrapper_is_the_query_it_holds`, `a_wrapper_nests_inside_other_queries_and_other_wrappers` and `errors_inside_the_held_query_are_its_own` in crates/reader/src/dsl/queries/wrapper_tests.rs
- AC-2: `a_wrapper_refuses_what_opensearch_refuses`, `a_wrapper_that_is_not_base64_or_not_json_is_refused` and `base64_decodes_padded_text_as_jackson_does` in crates/reader/src/dsl/queries/wrapper_tests.rs
- AC-3: `a_held_query_is_charged_before_it_is_recorded_and_given_back_after`, `a_held_query_is_recorded_within_what_the_request_has_left` and `a_held_query_nests_no_deeper_than_one_body_may` in crates/reader/src/dsl/queries/wrapper_tests.rs; `depth_counts_enclosing_containers_from_the_base` and `remaining_is_the_limit_less_what_is_held` in crates/reader/src/dsl/tokens_tests.rs; `a_wrapper_answers_as_the_query_it_holds` in crates/node/tests/it/search_wrapper_terms_set.rs
- AC-4: `terms_set_reads_terms_a_minimum_and_a_boost` and `terms_set_refuses_what_opensearch_refuses` in crates/reader/src/dsl/queries/terms_set_tests.rs
- AC-5: `terms_set_builds_a_covering_query_of_the_field_term_queries` and `terms_set_refuses_a_minimum_it_cannot_read` in crates/reader/src/dsl/queries/terms_set_tests.rs
- AC-6: `terms_set_matches_documents_holding_their_own_minimum_of_the_terms` and `terms_set_takes_a_script_minimum_with_the_number_of_terms` in crates/reader/src/dsl/queries/terms_set_tests.rs
