# Hybrid min_score: verified

Run on 2026-12-03 in a Linux cloud sandbox (emulator store, so numbers are provisional): `cargo test -p oss-coordinator --test it hybrid_fusion`, `cargo test -p oss-reader --test it hybrid`, `cargo test -p oss-node --all-features --test it hybrid`, `cargo test -p oss-compat --test node_cluster hybrid` (thirteen hybrid fixtures, two new).

- AC-1: `a_min_score_cuts_the_fused_scores_and_the_total_counts_what_passes`
- AC-2: `a_min_score_cuts_the_fused_scores_and_the_total_counts_what_passes`, `a_min_score_total_is_held_to_the_tracked_bound_and_a_shard_with_no_hits_adds_nothing`
- AC-3: `a_min_score_is_left_to_the_fused_scores_not_the_sub_queries_or_the_aggregations`
- AC-4: `an_assembled_node_answers_every_hybrid_fixture_as_the_stock_plugin_did`
