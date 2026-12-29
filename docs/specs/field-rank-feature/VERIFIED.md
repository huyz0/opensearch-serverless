# Verified: rank_feature

- AC-1: `a_mapping_holds_a_rank_feature_field` in crates/doc/tests/it/rank_feature.rs
- AC-2: `a_value_is_one_feature_term_at_its_encoded_frequency` and `refused_values_carry_java_s_messages` in crates/doc/tests/it/rank_feature.rs
- AC-3: `each_function_is_read_with_java_s_defaults` and `malformed_queries_are_refused_with_java_s_messages` in crates/search/src/dsl/queries/rank_feature_tests.rs; `each_function_scores_the_feature_and_refusals_carry_java_s_messages` in crates/node/tests/it/rank_feature.rs
- AC-4: `each_function_scores_the_feature_and_refusals_carry_java_s_messages` in crates/node/tests/it/rank_feature.rs
