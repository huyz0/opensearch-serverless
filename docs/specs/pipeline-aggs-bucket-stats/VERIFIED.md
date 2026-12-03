# Verified: percentiles_bucket and extended_stats_bucket

Recorded on 2026-12-03. `PipelineBucketStats.java` was compiled with `PipelineRecordings.java` against the 3.3.0 distribution's `lib/` jars and wrote `java-bucket-stats-3.3.0.txt` (20 lines: both kinds for both paths and gap policies, chosen percents keyed and not, no percents, no buckets, `sigma` 0 and 3.5, one bucket, and the builder refusals). The classes behind these results read the same in the 3.10.0 source.

- AC-1: `both_kinds_give_the_bytes_java_wrote_for_both_gap_policies_and_paths` (`crates/reader/src/aggs/pipeline/bucket_stats_tests.rs`)
- AC-2: `chosen_percents_keyed_or_not_and_no_values_give_the_recorded_bytes`
- AC-3: `sigma_no_buckets_and_one_bucket_give_the_recorded_bytes`
- AC-4: `options_are_read_defaulted_and_refused_as_java_does`
- AC-5: `percentiles_and_extended_stats_buckets_are_written_beside_the_terms` (`crates/node/tests/it/search_pipelines.rs`)

Each test was seen red:
- The unit tests failed against mutated rounding, percent bound and defaults.
- The node test failed with the two type names unregistered.

Not run locally: the full gate, coverage and mutation, which are left to CI.
