# Verified: geo_centroid and geo_bounds under a grid

Recorded on 2026-12-03.

- AC-1: `each_cell_answers_the_centroid_and_bounds_of_its_points` (`crates/search/src/aggs/bucket/geo_grid_subs_tests.rs`)
- AC-2: `each_cell_reserves_a_geo_state` (`geo_grid_subs_tests.rs`)
- AC-3: `a_grids_cells_answer_their_centroids_over_three_shards` (`crates/node/tests/it/geo_aggs.rs`)

Each was seen red: AC-1 and AC-2 with the grids taken out of the parse rule (the request was refused), and AC-2 with the geo state's extra bytes set to 0.

Run locally: `cargo test -p oss-reader --lib` (1,463 passed), `cargo test -p oss-node --all-features --test geo_aggs` (4 passed). Not run locally: coverage and mutation, which are left to CI.
