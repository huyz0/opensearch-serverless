# Verified: `_cat/segments`

Run on 2026-12-03 in a Linux sandbox: `cargo test -p oss-node --all-features --test cat_segments` (4 passed), the tests seen red first with no route ("no handler found"), and the review's checks (no `ip` by default, the row bound, `bytes` only when drawn, the size sort) seen red against the first version; `cargo test -p oss-meta --lib commit_segments` (1 passed, written with the grouping it tests).

- AC-1: `a_row_is_a_segment_of_each_live_commit_at_a_get_a_shard` in crates/node/tests/it/cat_segments.rs
- AC-2: `a_row_is_a_segment_of_each_live_commit_at_a_get_a_shard` in crates/node/tests/it/cat_segments.rs
- AC-3: `the_columns_answer_by_alias_and_docs_only_when_named` in crates/node/tests/it/cat_segments.rs
- AC-4: `past_the_shard_bound_nothing_is_read` in crates/node/tests/it/cat_segments.rs
- AC-5: `past_the_row_bound_the_table_is_refused` in crates/node/tests/it/cat_segments.rs
