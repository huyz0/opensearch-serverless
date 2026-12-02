# Verified: common terms

- AC-1: `the_query_is_read_with_opensearch_s_defaults` and `the_query_is_refused_with_the_builder_s_messages` in crates/reader/src/dsl/queries/common_tests.rs
- AC-2: `the_query_builds_the_engine_s_common_terms_query` and `the_query_refuses_what_this_node_cannot_answer` in crates/reader/src/dsl/queries/common_tests.rs
- AC-3: `a_search_requires_the_rare_terms_and_scores_the_frequent_ones` and `a_sorted_min_score_or_terminated_search_rewrites_the_query_too` in crates/reader/src/dsl/queries/common_tests.rs
