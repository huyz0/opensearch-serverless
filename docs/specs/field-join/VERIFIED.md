# Verified: join, parent_id

- AC-1: `a_mapping_holds_one_join_field` in crates/doc/tests/it/join.rs
- AC-2: `a_document_indexes_its_relation_and_the_id_it_joins_on`, `refused_values_carry_java_s_messages` and `the_terms_are_untokenized_with_sorted_doc_values` in crates/doc/tests/it/join.rs; `children_are_found_by_their_parent_s_id` in crates/node/tests/it/join.rs
- AC-3: `the_query_is_read_as_java_reads_it` and `the_child_s_parent_id_term_is_filtered_to_its_relation` in crates/search/src/dsl/queries/parent_id_tests.rs; `children_are_found_by_their_parent_s_id` in crates/node/tests/it/join.rs
- AC-4: `children_are_found_by_their_parent_s_id` in crates/node/tests/it/join.rs
