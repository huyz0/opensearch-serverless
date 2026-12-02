# Verified: span_multi

- AC-1: `span_multi_reads_its_match_query_boost_and_name` and `span_multi_refuses_what_opensearch_refuses` in crates/reader/src/dsl/queries/span_multi_tests.rs
- AC-2: `span_multi_builds_lucene_s_wrapper`, `span_multi_refuses_what_this_node_cannot_build` and `span_multi_is_refused_on_a_field_that_pins_an_analyzer` in crates/reader/src/dsl/queries/span_multi_tests.rs
- AC-3: `span_multi_finds_the_documents_its_terms_match_in_place` in crates/reader/src/dsl/queries/span_multi_tests.rs
