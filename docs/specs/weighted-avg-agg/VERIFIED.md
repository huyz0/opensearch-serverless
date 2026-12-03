# Verified: weighted_avg aggregation

- AC-1: `each_value_counts_its_documents_weight` (`crates/reader/src/aggs/metric/weighted_tests.rs`)
- AC-2: `a_missing_stands_in_for_a_value_or_a_weight`
- AC-3: `a_document_with_several_weights_fails_the_shard`
- AC-4: `shards_reduce_by_compensated_sums_and_write_the_average`
- AC-5: `a_bucket_holds_a_weighted_avg_of_its_documents`
- AC-6: `the_body_is_read_as_stock_reads_it`
- AC-7: `a_weighted_avg_reduces_over_two_shards` (`crates/node/tests/it/coordinate.rs`)

Seen red: AC-2 failed with the weight's `missing` dropped from the node. The engine tests in lucene-rust (#688) failed before the collector existed.
