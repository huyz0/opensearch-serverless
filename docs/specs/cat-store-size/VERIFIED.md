# Verified: `_cat/indices` size columns from each live commit

Run on 2026-12-02 in a Linux sandbox: `cargo test -p oss-node --all-features --test cat_routes` (13 passed), `cargo test -p oss-coordinator --test it cat` (13 passed). The two size tests were seen red with the size reads planted off; the sort test red with the sort before the fill; the unit-layout test red with the layout ignored (`split 5b`) and with such rows left null (`split null`).

- AC-1: `the_size_columns_sum_each_live_commit_when_asked_and_cost_a_get_a_shard` in crates/node/tests/it/cat_routes.rs
- AC-2: `the_size_columns_sum_each_live_commit_when_asked_and_cost_a_get_a_shard` in crates/node/tests/it/cat_routes.rs
- AC-3: `the_size_columns_are_refused_past_their_shard_bound_before_any_read` in crates/node/tests/it/cat_routes.rs
- AC-4: `a_size_reads_as_stock_draws_it_and_its_columns_only_when_asked` in crates/coordinator/tests/it/cat.rs
- AC-5: `a_sort_by_size_orders_bytes_and_reads_the_sizes_it_sorts_by` in crates/node/tests/it/cat_routes.rs
- AC-6: `an_index_laid_out_in_units_sums_its_live_units_alone` and `the_size_columns_sum_each_live_commit_when_asked_and_cost_a_get_a_shard` in crates/node/tests/it/cat_routes.rs
