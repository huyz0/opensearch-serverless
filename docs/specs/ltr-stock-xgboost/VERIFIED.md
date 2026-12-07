# Verification

These results describe the initial migration release. The follow-up [LTR workflow parity verification](../ltr-workflow-parity/VERIFIED.md) covers named scores, model export, normalization and three-shard order.

Stock OpenSearch 3.10.0 build `b9f09249b4a9922f0d0bc5bb8f62f90cf95e5eea` with LTR 3.10.0.0 ran the [workflow](../../../fixtures/stock-plugins/ltr-xgboost.json) twice. The recordings matched. The stock dump scored the missing feature 5.0 and the explicit zero 2.0. The model with `missing_as_zero` scored both 2.0.

The same 14 recorded requests ran unchanged against one assembled serverless node backed by a local RustFS bucket. All 14 HTTP statuses matched. Both reranks and the named feature-set search returned the same ordered IDs, scores and `_ltrlog` values, including tied scores and raw missing features. Serverless omits `matched_queries` for the named `sltr` filter. Its model export returns the definition as JSON text and omits the empty `feature_normalizers` object. Index and store bookkeeping, invalid-definition error details, and delete metadata also differ.

An additional local replay indexed 48 documents across three primary shards. The named feature log and both model searches matched stock on every document's score and feature values. The order within equal scores differed between engines.

An offline XGBoost 3.1.3 training run used eight groups of four rows, with `unused=1` for every row and `present` alternating between 0 and missing. The labels alternated between 0 and 1. One depth-one `rank:pairwise` tree used the histogram method, base score 0, learning rate 1, seed 7, minimum child weight 0 and L2 penalty 0. Stock and serverless both matched the offline margins of −1.0 for zero and +1.0 for missing. With `missing_as_zero`, both engines scored both documents −1.0, matching offline prediction with the missing input filled. The sorted compact definition JSON had SHA-256 `96e3b12342b67dc218537879492797300e74062380cf39e5e8b968afb9d5fe86`. [XGBoost CPU release](https://pypi.org/project/xgboost-cpu/3.1.3/)

- AC-1: `stock_xgboost_dump_uses_named_features_and_missing_direction`, `stock_xgboost_dump_envelope_applies_objective_and_missing_as_zero`, and `stock_xgboost_model_upload_uses_the_existing_store_budget`. The dump evaluator test failed before the parser change with an expected-object error.
- AC-2: `stock_xgboost_rescore_distinguishes_missing_and_zero` checks missing, zero, inactive features, ranking order and the raw training log through HTTP. `xgboost_a_missing_value_follows_its_default_direction` and the existing evaluator tests cover the saved-model path.
- AC-3: `stock_xgboost_dump_refuses_malformed_and_oversized_trees` and `a_definition_over_the_size_bound_is_refused`.
- AC-4: `stock_xgboost_model_upload_uses_the_existing_store_budget` measures 3 GETs, 2 PUTs and zero LISTs for model creation from a feature set on the emulator. `scoring_a_hit_allocates_nothing` covers the dump evaluator alongside the existing model formats.
- AC-5: `stock_xgboost_load_reserves_and_releases_parse_scratch` refuses the cold load under measured pool pressure and verifies the post-load charge is just the retained model.
- AC-6: `a_structured_upload_that_exceeds_the_json_budget_never_reads_the_store` covers request admission. `stock_xgboost_model_upload_uses_the_existing_store_budget` covers the empty and nonempty normalizer maps.
- AC-7: `a_padded_saved_xgboost_model_loads_when_its_tokens_fit` and `decoder_charges_spaces_inside_json_strings` cover the separate token and text bounds. `a_cold_feature_set_charges_json_scratch_and_retained_parameter_slots` checks rejection, release, and the three-GET cold budget. `a_stock_xgboost_sigmoid_preserves_positive_subnormal_scores` covers the stock sigmoid.

The initial focused reader and node LTR runs passed 78 tests, including the [concurrent cache checks](../ltr-concurrent-loads/VERIFIED.md). The padded-model, memory-pressure, and sigmoid regressions each failed before the corresponding fix. After those fixes, all 58 focused reader and node library and server tests passed under Nextest.
