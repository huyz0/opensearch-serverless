# Verified: the write APIs accept `timeout` and `wait_for_active_shards`

- AC-1: `a_bulk_accepts_timeout_and_wait_for_active_shards` in crates/node/tests/server/bulk_route.rs
- AC-2: `a_write_accepts_timeout_and_wait_for_active_shards` in crates/node/tests/server/doc_route.rs and `an_update_accepts_timeout_and_wait_for_active_shards` in crates/node/tests/server/update_route.rs
- AC-3: `the_counts_stock_reads_are_accepted` in crates/node/src/doc_route/write_params.rs and `a_bulk_accepts_timeout_and_wait_for_active_shards` in crates/node/tests/server/bulk_route.rs
- AC-4: `the_timeouts_stock_reads_are_accepted` in crates/node/src/doc_route/write_params.rs and `a_bulk_accepts_timeout_and_wait_for_active_shards` in crates/node/tests/server/bulk_route.rs
