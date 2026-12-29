# Verified: has_child, has_parent

- AC-1: `has_child_is_read_as_java_reads_it` and `has_parent_is_read_as_java_reads_it` in crates/search/src/dsl/queries/has_join_tests.rs
- AC-2: `each_side_is_filtered_to_its_relation_and_joined_by_the_parent_id` and `a_missing_join_or_relation_is_a_shard_failure_unless_ignored` in crates/search/src/dsl/queries/has_join_tests.rs
- AC-3: `parents_and_children_are_found_by_each_other_s_matches` in crates/node/tests/it/join_queries.rs
- AC-4: `parents_and_children_are_found_by_each_other_s_matches` in crates/node/tests/it/join_queries.rs
- AC-5: `each_join_reserves_its_ordinals_by_score_mode` and `a_named_join_is_counted_again_and_the_search_reserves_it` in crates/search/src/search_join_tests.rs
