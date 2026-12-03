# Verified: `collect_mode` of `terms` and `multi_terms`

Recorded on 2026-12-03.

- AC-1: `a_collect_mode_is_read_and_checked_as_java_reads_it` (`crates/reader/src/aggs/bucket/terms_collect_mode_tests.rs`)
- AC-2: `a_collect_mode_is_read_and_checked_as_java_reads_it` (`terms_collect_mode_tests.rs`), and the unknown-mode case of `bad_and_unserved_options_fail_as_java_fails` (`crates/reader/src/aggs/bucket/multi_tests.rs`)

Seen red: before the change both parsers refused `collect_mode` as not supported, which failed AC-1. The messages are read from `SubAggCollectionMode.parse` and `ObjectParser.ValueType.STRING` at 3.10.0, not recorded.

Run locally: `cargo test -p oss-reader --lib`.
