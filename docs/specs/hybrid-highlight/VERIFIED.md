# Hybrid highlight: verified

Run on 2026-12-03 in a Linux cloud sandbox (emulator store, so numbers are provisional): `cargo test -p oss-reader --test it hybrid`, `cargo test -p oss-node --all-features --test it hybrid`, `cargo test -p oss-compat --test node_cluster hybrid` (fifteen hybrid fixtures, two new).

- AC-1: `a_highlight_marks_the_terms_of_every_sub_query`, `a_highlight_is_planned_over_every_sub_query_s_query`
- AC-2: `an_assembled_node_answers_every_hybrid_fixture_as_the_stock_plugin_did`
