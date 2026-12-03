# Hybrid post_filter: verified

Run on 2026-12-03 in a Linux cloud sandbox (emulator store, so numbers are provisional): `cargo test -p oss-reader --test it hybrid`, `cargo test -p oss-node --all-features --test it hybrid`, `cargo test -p oss-compat --test node_cluster hybrid` (eleven hybrid fixtures, two new).

- AC-1: `a_post_filter_narrows_the_hits_and_the_total_but_not_the_aggregations`
- AC-2: `an_assembled_node_answers_every_hybrid_fixture_as_the_stock_plugin_did`
