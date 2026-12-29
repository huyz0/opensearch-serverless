# Verified: index `_segments`

Run on 2026-12-03 in a Linux sandbox:
- `cargo test -p oss-node --all-features --test index_segments`: 4 passed. The tests were seen red first, with no route ("no handler found"). The review's cases (an index with nothing to draw left out, `ignore_unavailable`, empty `attributes` not drawn) were seen red against the first version.
- `cargo test -p oss-node --all-features --lib security_authz`: passed. The rule test was seen red first, without its row.

- AC-1: `each_live_commits_segments_at_a_get_a_shard` in crates/node/tests/it/index_segments.rs
- AC-2: `a_one_segment_shard_draws_its_live_count` in crates/node/tests/it/index_segments.rs
- AC-3: `a_failed_read_is_counted_and_the_bounds_hold` in crates/node/tests/it/index_segments.rs
- AC-4: `past_the_segment_bound_the_answer_is_refused` in crates/node/tests/it/index_segments.rs
