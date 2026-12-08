# Verified: stock LTR parity

- AC-1: `a_saved_model_scores_by_named_features_and_base_weights`, `missing_as_zero_and_the_sigmoid_follow_the_stock_parser` and `a_bad_saved_model_is_refused` in crates/reader/src/ltr/xgboost/raw.rs (the first two seen red with the type unrouted). Hand-built models read from the stock parser's source; no recorded stock run yet, so scores are provisional.
- AC-2: `the_opendistro_root_serves_the_store_routes` in crates/node/tests/server/ltr_stock_stats.rs
