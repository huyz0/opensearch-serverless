# Hybrid query: verified

Run on 2026-12-03 in a Linux cloud sandbox (emulator store, so numbers are provisional): `cargo test -p oss-node --all-features --test it hybrid`, `cargo test -p oss-reader --test it search_pipeline`, `cargo test -p oss-coordinator --test it hybrid_fusion`, `cargo test -p oss-reader fusion`, `cargo test -p oss-compat --test node_cluster` (hybrid fixtures).

- AC-1: `a_hybrid_search_answers_every_document_a_sub_query_matches_best_first`
- AC-2: `a_depth_keeps_that_many_hits_a_sub_query_and_the_total_still_counts_every_match`
- AC-3: `a_page_past_the_first_needs_a_depth`
- AC-4: `a_hybrid_search_needs_a_normalization_processor`
- AC-5: `what_is_not_fused_is_refused_by_name`
- AC-6: `weights_must_fit_the_sub_queries_and_the_failure_is_the_phase`
- AC-7: `a_hybrid_query_is_the_top_level_query_only`
- AC-8: `a_pipeline_with_a_normalization_processor_leaves_other_searches_alone`
- AC-9: `a_cold_hybrid_search_then_a_warm_one`
- AC-10: `the_pipeline_s_other_processors_run_around_the_fusion`, `a_filter_over_a_hybrid_query_joins_its_own_filter`
- AC-11: `a_total_turned_off_is_not_written`
- AC-12: `an_assembled_node_answers_every_hybrid_fixture_as_the_stock_plugin_did`
- AC-13: `min_max_with_arithmetic_weights_matches_the_recorded_scores`, `l2_divides_by_the_norm_over_every_shard`, `geometric_and_harmonic_skip_the_zero_a_missing_hit_gives`, `the_extremes_span_the_shards_not_one_of_them`
- AC-14: `the_normalization_processor_refuses_what_stock_refuses`, `the_normalization_processor_sets_the_search_s_fusion`
- AC-15: `equal_fused_scores_order_by_document_within_a_shard_then_by_shard`, `the_extremes_span_the_shards_and_the_merge_takes_the_fused_order`
- AC-16: `a_hybrid_item_of_a_multi_search_is_fused_and_gated_as_a_search_is`
