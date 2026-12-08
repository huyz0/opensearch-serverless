# Verified: stock LTR parity

- AC-1: `a_saved_model_scores_by_named_features_and_base_weights`, `missing_as_zero_and_the_sigmoid_follow_the_stock_parser` and `a_bad_saved_model_is_refused` in crates/reader/src/ltr/xgboost/raw.rs (the first two seen red with the type unrouted). Hand-built models read from the stock parser's source; no recorded stock run yet, so scores are provisional.
- AC-2: `the_opendistro_root_serves_the_store_routes` in crates/node/tests/server/ltr_stock_stats.rs
- AC-3: `a_derived_expression_feature_reads_other_features_and_params` in crates/node/tests/it/ltr_rescore.rs, `an_expression_reads_features_and_numeric_params` and the two beside it in crates/reader/src/ltr/derived.rs, `a_derived_expression_feature_is_checked_against_the_set_at_put` in crates/node/tests/server/ltr_stock_stats.rs
- AC-4: `a_script_feature_runs_its_painless_score_script_with_the_query_params` in crates/node/tests/it/ltr_rescore.rs, the two tests in crates/reader/src/ltr/script_feature.rs, `a_script_feature_is_checked_at_put` in crates/node/tests/server/ltr_stock_stats.rs
- AC-5: `a_validation_block_is_checked_without_a_search` in crates/node/tests/server/ltr_stock_stats.rs and the two tests in crates/reader/src/ltr/validation.rs
- AC-6: `a_model_sltr_query_scores_every_hit_with_the_model` in crates/node/tests/it/ltr_rescore.rs and `a_search_scores_at_most_the_limit_documents` in crates/reader/src/search_ltr_query.rs
