# Verified: span queries

- AC-1: `every_span_query_is_read_with_opensearch_s_defaults` and `each_parser_refuses_with_its_builder_s_messages` in crates/reader/src/dsl/queries/spans_tests.rs
- AC-2: `each_query_builds_lucene_s_span_tree`, `the_builder_refuses_as_lucene_does` and `a_span_tree_is_held_to_the_clause_limit` in crates/reader/src/dsl/queries/spans_build_tests.rs
- AC-3: `span_queries_find_the_documents_whose_words_are_so_arranged` and `a_span_term_scores_as_a_term_query` in crates/reader/src/dsl/queries/spans_search_tests.rs
- AC-4: `a_span_query_s_terms_are_highlighted` in crates/reader/src/dsl/queries/spans_build_tests.rs
