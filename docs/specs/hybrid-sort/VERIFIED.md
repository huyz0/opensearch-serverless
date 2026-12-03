# Hybrid sort: verified

Run on 2026-12-03 in a Linux cloud sandbox (emulator store, so numbers are provisional): `cargo test -p oss-reader --test it hybrid`, `cargo test -p oss-coordinator --test it hybrid`, `cargo test -p oss-node --all-features --test it hybrid`, `cargo test -p oss-compat --test node_cluster hybrid` (seventeen hybrid fixtures, two new).

- AC-1: `a_field_sort_orders_the_sub_queries_own_hits_and_fuses_nothing`, `a_field_sorted_hybrid_search_skips_the_fusion_and_keeps_the_merge_order`
- AC-2: `a_sorted_hybrid_search_pages_by_search_after`, `an_assembled_node_answers_every_hybrid_fixture_as_the_stock_plugin_did`
- AC-3: `what_is_not_fused_is_refused_by_name_with_a_501`
