# Verified: grid aggregation inside a filter

- AC-1: `a_grid_inside_a_filter_holds_the_cells_of_the_filters_documents` (`crates/reader/src/aggs/bucket/geo_grid_filter_tests.rs`)
- AC-2: `the_grids_of_two_shards_reduce_cell_for_cell`
- AC-3: `a_grid_under_a_filter_reserves_its_cells_sub_aggregations`
- AC-4: `a_grid_deeper_than_a_top_level_single_bucket_is_refused`

Seen red: with the parser's rule off, AC-1 to AC-3 failed on the refusal; before the reservation counted the grid's sub-aggregations, AC-3 reserved 680 bytes for both bodies.
