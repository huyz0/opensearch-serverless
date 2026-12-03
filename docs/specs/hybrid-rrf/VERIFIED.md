# Hybrid RRF: verified

Run on 2026-12-03 in a Linux cloud sandbox (emulator store, so numbers are provisional): `cargo test -p oss-reader fusion`, `cargo test -p oss-reader --test it search_pipeline`, `cargo test -p oss-coordinator --test it hybrid_fusion`, `cargo test -p oss-node --all-features --test it hybrid`, `cargo test -p oss-compat --test node_cluster hybrid`.

- AC-1: `the_score_ranker_processor_sets_reciprocal_rank_fusion`
- AC-2: `the_score_ranker_processor_refuses_with_the_plugin_s_messages`
- AC-3: `a_rank_scores_one_over_the_constant_and_the_place_rounded_to_ten_decimals`
- AC-4: `a_hit_is_ranked_among_every_shard_s_hits_with_equal_scores_by_document_then_shard`, `reciprocal_rank_fusion_ranks_over_the_shards_and_the_merge_takes_its_order`
- AC-5: `the_sub_queries_ranks_are_weighted_and_summed_and_a_missing_one_adds_nothing`
- AC-6: `rrf_weights_must_fit_the_sub_queries`
- AC-7: `an_assembled_node_answers_every_hybrid_fixture_as_the_stock_plugin_did`, `a_score_ranker_fuses_by_reciprocal_rank_over_the_sub_queries`
