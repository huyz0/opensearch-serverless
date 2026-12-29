# Verified: a scroll's `preference=_shards:<ids>`

Run on 2026-12-02 in a Linux sandbox: `cargo test -p oss-node --all-features --test search_preference` (4 passed), seen red before the change (the scroll refused `preference`); `cargo test -p oss-meta --test descriptors point_in_time_capture` (11 passed, the narrowed capture held to a capture's constant and 1 GET), which did not compile before `capture_shards` existed; `cargo test -p oss-node --all-features --test it scroll` and `--test pit_route` unchanged and passing.

- AC-1: `a_scroll_reads_only_the_shards_its_preference_names` in crates/node/tests/it/search_preference.rs
- AC-2: `a_scroll_reads_only_the_shards_its_preference_names` in crates/node/tests/it/search_preference.rs
- AC-3: `a_scroll_reads_only_the_shards_its_preference_names` in crates/node/tests/it/search_preference.rs
- AC-4: `a_narrowed_capture_freezes_and_reads_only_the_shards_it_names` in crates/meta/tests/it/descriptors/point_in_time_capture.rs
