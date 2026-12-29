# Verified: `date_range` bounds take date math

Run on 2026-12-02 in a Linux sandbox: `cargo test -p oss-reader --lib date_range` (10 passed), `cargo test -p oss-node --features reader,writer,coordinator --test date_range_math` (1 passed; before the change it answered 400 "date math in the [date_range] bound [now-1d/d] is not supported by this node yet").

- AC-1: `now_and_anchored_math_resolve_at_the_requests_instant_and_then_sort` and `a_sub_aggregations_math_resolves_too` in crates/search/src/aggs/bucket/date_range_math_tests.rs
- AC-2: `bad_math_is_refused_when_parsed` in crates/search/src/aggs/bucket/date_range_math_tests.rs
- AC-3: `math_left_unresolved_is_read_at_the_shards_clock` in crates/search/src/aggs/bucket/date_range_math_tests.rs
- AC-4: `a_date_range_of_now_math_counts_each_document_against_the_requests_instant` in crates/node/tests/it/date_range_math.rs
