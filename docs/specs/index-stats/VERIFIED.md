# Verified: index `_stats`

Run on 2026-12-03 in a Linux sandbox:
- `cargo test -p oss-node --all-features --test index_stats`: 6 passed. The tests were seen red first, with no route ("no handler found"). The failed-read test (AC-7) was seen red against a version that summed a failed read as 0.
- `cargo test -p oss-node --all-features --lib security_authz`: passed. The rule test was seen red first, without its rows.
- `cargo test -p oss-meta --lib commit_segments`: 1 passed, with the commit's bytes added to it.

- AC-1: `docs_and_store_named_read_each_live_commit_at_a_get_a_shard` in crates/node/tests/it/index_stats.rs
- AC-2: `docs_and_store_named_read_each_live_commit_at_a_get_a_shard` in crates/node/tests/it/index_stats.rs
- AC-3: `the_plain_call_draws_every_metric_but_docs_and_store_and_reads_no_shard` in crates/node/tests/it/index_stats.rs
- AC-4: `a_commit_without_a_live_count_leaves_docs_out_never_a_short_sum` in crates/node/tests/it/index_stats.rs
- AC-5: `past_the_shard_bound_no_commit_is_read` in crates/node/tests/it/index_stats.rs
- AC-6: `every_index_named_is_counted_and_a_missing_one_is_not_found` in crates/node/tests/it/index_stats.rs
- AC-7: `a_shard_that_does_not_read_is_failed_and_its_index_sums_left_out` in crates/node/tests/it/index_stats.rs
