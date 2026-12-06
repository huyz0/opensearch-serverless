# Hybrid explain: verified

Run on 2026-12-03 in a Linux cloud sandbox (emulator store, so numbers are provisional): `cargo test -p oss-reader --test it hybrid`, `cargo test -p oss-reader --lib fetch::explain`, `cargo test -p oss-node --all-features --test it hybrid`, `cargo test -p oss-compat --test node_cluster hybrid` (nineteen hybrid fixtures, one new).

- AC-1: `an_explain_gives_each_hit_the_explanation_of_every_sub_query_under_a_combined_score`, `an_explain_is_given_once_over_the_union_with_one_detail_a_sub_query`, `an_assembled_node_answers_every_hybrid_fixture_as_the_stock_plugin_did`
- AC-1 (placement): `an_explain_stays_with_its_hit_over_a_page_a_depth_a_collapse_and_a_min_score`, `an_explain_with_no_page_gives_no_explanation_and_a_missing_one_is_refused_up_front`
- AC-2: `an_explain_of_a_sub_query_the_node_cannot_explain_is_refused_by_name`
- AC-3: `an_explain_adds_no_object_store_request_to_a_cold_hybrid_search`
- AC-4: `cargo test --locked -p oss-node --test knn_validation -- --nocapture` passed on WSL. The new regression reported two ANN executions on main. With the fix, direct top-k, inline radial, and bad-dimension queries returned 501 with unchanged ANN counters, operations, and read bytes. A subsequent query-only search read the still-cold vector pages.
