# Verified: geotile_grid and geohex_grid aggregations

- AC-1: `a_precision_out_of_range_is_refused_with_the_recorded_text` in crates/reader/src/aggs/bucket/geo_cell_tests.rs (the range texts and defaults); the string, float and non-numeric forms through the replay `an_assembled_node_serves_the_geotile_grid_as_stock_opensearch_did` in crates/compat/tests/node_cluster/geo.rs
- AC-2: `the_tile_of_every_recorded_point_gives_the_recorded_grid` in crates/reader/src/aggs/bucket/geo_cell_tests.rs
- AC-3: `the_hex_cell_of_every_recorded_point_gives_the_recorded_grid` in crates/reader/src/aggs/bucket/geo_cell_tests.rs
- AC-4: `an_assembled_node_serves_the_geohex_grid_as_stock_opensearch_did` in crates/compat/tests/node_cluster/geo.rs
- AC-5: `shards_reduce_to_the_most_documents_then_the_larger_cell` in crates/reader/src/aggs/bucket/geo_grid_tests.rs

The recording is `fixtures/compat/geo/aggs-geo.json` (OpenSearch 3.10.0). `fixtures/geo-grid/aggs-geo-3.10.0.txt` is derived from it. The cell tests were seen failing against stubs before the cells were written. Replay steps not run: a `geo_bounds` under a bucket and a grid under a `terms`. The full gate with coverage and mutation is left to CI.
