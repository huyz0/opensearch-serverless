# Verified: percolator extracted terms and the candidate query

- AC-1: `term_terms_phrase_and_multi_phrase`, `boolean_queries`, `boolean_minimum_should_match`, `exact_matches`, `must_and_should_clauses`, `wrappers_synonyms_and_blended_terms`, `span_queries`, `match_no_docs_and_match_all`, `unknown_clauses_and_ranges`, `dis_max_and_function_score`, `duplicated_clauses_and_empty_queries` and `a_build_that_can_change_and_lucene_s_visit_order` in crates/reader/src/percolate_analyze/tests.rs; `compound_queries` and `a_field_an_extension_analyses_is_unknown` in crates/reader/src/percolate_analyze/dsl_tests.rs
- AC-2: `term_level_and_full_text_queries`, `compound_queries`, `ranges_nested_and_the_time_are_unknown` and `a_field_an_extension_analyses_is_unknown` in crates/reader/src/percolate_analyze/dsl_tests.rs
- AC-3: NOT-RUN: part B, the candidate query, is the next change.
- AC-4: NOT-RUN: part B, the candidate query, is the next change.
- AC-5: NOT-RUN: part C, the writer's fields, follows parts B and D.
- AC-6: NOT-RUN: part C, the writer's fields, follows parts B and D.
- AC-7: NOT-RUN: part D, the field mode and the stored-script refusal, follows part B.
