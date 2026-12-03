# Hybrid aggregations: verified

Run on 2026-12-03 in a Linux cloud sandbox (emulator store, so numbers are provisional): `cargo test -p oss-node --all-features --test it hybrid`, `cargo test -p oss-compat --test node_cluster hybrid` (nine hybrid fixtures, two new).

- AC-1: `aggregations_cover_every_document_a_sub_query_matches_not_the_page`
- AC-2: `aggregations_cover_every_document_a_sub_query_matches_not_the_page`
- AC-3: `an_assembled_node_answers_every_hybrid_fixture_as_the_stock_plugin_did`
- AC-4: `an_assembled_node_answers_every_hybrid_fixture_as_the_stock_plugin_did`
- AC-5: `an_assembled_node_answers_every_hybrid_fixture_as_the_stock_plugin_did`
