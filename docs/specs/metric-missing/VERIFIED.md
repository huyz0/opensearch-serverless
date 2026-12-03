# Verified: `missing` on the numeric metrics

Recorded on 2026-12-03. The expected values follow the Java rules in the spec (`Double.parseDouble`, and `MissingValues.replaceMissing`'s `doubleValues` for every metric but `value_count`), read from the 3.10.0 source; no new fixture was recorded.

- AC-1: `a_document_without_a_value_reads_the_missing_one` (`crates/reader/src/aggs/metric/missing_tests.rs`)
- AC-2: `what_this_node_cannot_encode_or_parse_is_refused`
- AC-3: `malformed_aggregations_fail_as_opensearch_fails_them` (`crates/reader/src/aggs/metric/tests.rs`), `options_this_node_does_not_serve_are_refused_by_name` (`extended_stats_tests.rs`), `compression_is_read_defaulted_and_refused_as_java_does` (`mad_tests.rs`)
- AC-4: `percentiles_and_percentile_ranks_read_the_missing_value` (`missing_tests.rs`), `options_the_node_does_not_serve_are_refused` (`percentiles_tests.rs`); both failed before the percentiles parser read the key (2026-12-03).

Each was seen red:
- AC-1 failed with `encoded` returning no value, with the float encoding's sign flip dropped, and with `median_absolute_deviation`'s column node given no missing value.
- AC-2 failed with `check` accepting every value.
- AC-3's three tests failed before they were changed, while they still asserted the parse-time refusal this change removes.

Run locally: `cargo test -p oss-reader --lib` (1,434 passed) and `cargo test -p oss-node --all-features --test it` (389 passed). Not run locally: coverage and mutation, which are left to CI.
