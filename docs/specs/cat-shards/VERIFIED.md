# `_cat/shards`: verified

Run on 2026-12-02 in a Linux sandbox: `cargo test -p oss-node --all-features --test cat_shards --test cat_routes --test cat_pattern_cap` and `cargo test -p oss-coordinator --test it cat::`. The three node tests were seen red (404) with the routes unregistered.

- AC-1: `the_default_columns_draw_a_started_primary_a_shard_from_the_records_alone` in crates/node/tests/it/cat_shards.rs, and `the_shard_table_sorts_by_size_under_either_name_and_draws_a_started_primary` in crates/coordinator/tests/it/cat.rs.
- AC-2: `store_reads_each_shard_commit_only_when_drawn` (the `cat.shards_store.requests` row).
- AC-3: `past_its_bounds_a_request_is_refused_before_any_shard_read`.
- AC-4: `docs_draws_each_shard_count_from_the_same_read_as_store` in crates/node/tests/it/cat_docs.rs.
