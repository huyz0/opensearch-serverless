# Verified: median_absolute_deviation aggregation

Recorded on 2026-12-03. `MadRecordings.java` was compiled against t-digest 3.3 alone and wrote `java-mad-3.10.0.txt` (18 lines). It copies the 3.10.0 methods, because this sandbox does not run downloaded jars. A first recording against the 3.3.0 distribution disagreed on every set of more than ten values: 3.3.0's `TDigestState` is an `AVLTreeDigest`, and it adds each deviation weighted. That disagreement is how the difference was found.

- AC-1: `each_value_set_gives_the_value_java_wrote` (`crates/reader/src/aggs/metric/mad_tests.rs`)
- AC-2: `no_value_writes_null_and_shards_reduce_as_java_reduces`
- AC-3: `compression_is_read_defaulted_and_refused_as_java_does`
- AC-4: `a_number_is_read_and_a_date_is_refused_as_java_refuses_it`
- AC-5: `a_median_absolute_deviation_answers_over_a_numeric_field` (`crates/node/tests/it/search_pipelines.rs`)
- AC-6: `one_median_absolute_deviation_passes_through_and_two_reduce` (`crates/coordinator/tests/it/agg_reduce.rs`)

Each was seen red:
- The unit tests failed against the 3.3.0 recording.
- The node test failed with the metric unregistered.
- The coordinator test failed with the pass-through removed.

Not run locally: the full gate, coverage and mutation, which are left to CI.
