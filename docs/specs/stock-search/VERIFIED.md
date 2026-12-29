# Verified: search on stock shards held by a Rust node

- AC-1: `crates/node/src/stock/stock_shards/search_tests.rs` `a_held_copy_answers_queries_over_its_last_refresh`.
- AC-2: `crates/node/src/stock/stock_shards/search_tests.rs` `a_search_refreshes_a_copy_whose_interval_passed`, `a_held_copy_answers_queries_over_its_last_refresh` and `the_refresh_interval_reads_as_stock_writes_it`.
- AC-3: `crates/node/src/stock/stock_shards/search_tests.rs` `the_view_is_kept_until_a_refresh_or_a_metadata_change`.
- AC-4: `crates/node/src/stock/stock_shards/search_tests.rs` `a_copy_not_held_or_not_in_the_state_is_not_found` and `an_engine_that_fails_shuts_the_copy_and_searches_go_elsewhere`.
- AC-5: `crates/node/src/stock/stock_shards/search_tests.rs` `the_metadata_reads_the_indexs_analyzers_settings_and_vector_mode`.
- AC-7: `crates/node/src/stock/stock_shards/search_tests.rs` `a_search_sorted_by_a_field_answers_in_its_order_with_its_values`.
- AC-8: `crates/node/src/stock/config_tests.rs` `a_member_holding_stock_shards_keeps_them_under_its_local_copy_directory`.
- AC-6: `docs/specs/stock-search/rig_compare.py`, run on 2026-12-29 against the 3.10.0 min rig with a debug member, printed `PASS rig-compare-java-primary: 17 searches, 14 gets and an mget answer alike on stock-1 (primary) and rust-rig-1 (replica)` and `PASS rig-compare-rust-primary: 17 searches, 14 gets and an mget answer alike on rust-rig-1 (primary) and stock-1 (replica)`, twice, and the member logged no warning or error. A search pinned to the Rust copy that the Rust copy could not answer fails the run, since the Java coordinator reports it as a failed shard.
