# Verified: the `terms` lookup

- AC-1: `a_lookup_refuses_what_opensearch_refuses` and `both_an_id_and_a_query_are_refused_once_the_fourth_argument_arrives` in crates/search/src/dsl/queries/terms_lookup_tests.rs
- AC-2: `a_lookup_takes_the_values_of_the_document_it_names`, `a_lookup_reads_with_its_routing_and_through_nested_paths`, `a_missing_document_or_an_empty_source_gives_no_values` and `a_lookup_without_a_host_or_by_query_or_stored_is_refused` in crates/search/src/dsl/queries/terms_lookup_tests.rs
- AC-3: `a_body_refused_after_its_lookup_reads_no_document`, `each_distinct_lookup_is_read_once_and_in_order`, `a_lookup_in_a_wrapper_is_read_like_any_other`, `a_failed_get_or_a_refused_charge_fails_the_request` and `a_request_reads_at_most_its_bound_of_lookups` in crates/search/src/dsl/queries/terms_lookup_tests.rs
- AC-4: `values_are_read_as_extract_raw_values_reads_the_filtered_source`, `a_path_splits_as_java_splits_it` and `a_source_that_is_not_json_or_too_large_is_refused` in crates/search/src/dsl/queries/terms_lookup_tests.rs
- AC-5: `a_terms_lookup_matches_the_values_of_the_document_it_reads` in crates/node/tests/it/terms_lookup.rs; `a_reader_without_document_reads_refuses_a_terms_lookup` in crates/node/tests/it/search_terms_lookup.rs; `terms_lookups_read_the_installed_documents_unless_security_is_on` in crates/node/src/search_tests.rs
