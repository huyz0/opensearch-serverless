# Verified: order buckets by a multi-value or sketch metric

Recorded on 2026-12-03.

- AC-1: `a_terms_orders_by_a_multi_value_or_sketch_metric` (`crates/reader/src/aggs/bucket/sub_order_metrics_tests.rs`)
- AC-2: `an_unknown_metric_name_is_refused_as_stock_refuses_it` (`sub_order_metrics_tests.rs`)
- AC-3: `a_terms_ordered_by_a_percentile_ranks_by_the_reduced_value` (`crates/node/tests/it/coordinate.rs`)

Seen red: with `sub_order.rs` as it was, AC-1 and AC-2 failed because `1.50` was refused as a single-value key. With only the new sort values removed, AC-1 failed because the buckets listed in term order.

The `median_absolute_deviation` case checks the order only: every tag of the test index holds values evenly spaced 16 apart, so their deviations are equal.

Run locally: `cargo test -p oss-reader --lib` and `cargo test -p oss-node --all-features --test it`. Not run locally: coverage and mutation, which are left to CI.
