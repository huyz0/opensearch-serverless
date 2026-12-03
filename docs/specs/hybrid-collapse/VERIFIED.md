# Hybrid collapse: verified

Run on 2026-12-03 in a Linux cloud sandbox (emulator store, so numbers are provisional): `cargo test -p oss-reader --test it hybrid`, `cargo test -p oss-coordinator --test it hybrid`, `cargo test -p oss-node --all-features --test it hybrid`, `cargo test -p oss-compat --test node_cluster hybrid` (eighteen hybrid fixtures, one new).

- AC-1: `a_collapse_keeps_the_best_fused_hit_of_each_group_and_the_total_counts_every_match`, `a_collapse_keeps_the_first_hit_of_each_group_in_the_fused_order_and_the_total_stays`, `a_collapse_over_shards_keeps_the_best_fused_hit_of_a_group_whichever_shard_holds_it`, `a_collapse_leaves_the_sub_queries_ungrouped_and_keys_each_hit_by_its_group`
- AC-2: `an_assembled_node_answers_every_hybrid_fixture_as_the_stock_plugin_did`
- AC-3: `what_is_not_fused_is_refused_by_name_with_a_501`
