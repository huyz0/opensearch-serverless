# Verified: bucket sub-aggregations of a keyword `terms`

Recorded on 2026-12-03.

- AC-1: `a_histogram_under_a_keyword_terms_counts_each_kept_terms_documents`, `a_range_filters_and_numeric_terms_under_a_keyword_terms_are_each_terms` (`crates/reader/src/aggs/bucket/keyword_two_pass_tests.rs`)
- AC-2: `a_field_with_no_more_terms_than_the_shard_size_gives_the_same_buckets_in_one_pass` (`keyword_two_pass_tests.rs`)
- AC-3: `an_order_by_a_metric_keeps_the_best_terms_and_their_histograms` (`keyword_two_pass_tests.rs`)
- AC-4: `include_missing_and_zero_count_terms_keep_their_buckets_and_counts` (`keyword_two_pass_tests.rs`)
- AC-5: `a_bucket_aggregation_under_a_nested_keyword_terms_is_still_refused`, `an_order_through_a_bucket_sub_aggregation_is_still_refused` (`keyword_two_pass_tests.rs`)
- AC-6: `the_bucket_limit_counts_the_kept_terms_buckets_not_every_terms` (`keyword_two_pass_tests.rs`)
- AC-7: `the_second_pass_makes_no_request` (`keyword_two_pass_tests.rs`)
- AC-8: `the_reservation_holds_the_second_pass_and_its_buckets` (`keyword_two_pass_tests.rs`)
- AC-9: `a_terms_split_by_a_date_histogram_answers_over_two_shards` (`crates/node/tests/it/coordinate.rs`)

Seen red: before the change every serving test was refused (400). With the plan forced to one pass, AC-6 failed with `too_many_buckets_exception`, which shows the second pass is what keeps the bucket count to the kept terms. AC-4 failed with the `missing` term's ordinal shift broken in `keyword_collect::accepted_where`.

The tests that pinned the old refusal now pin it one level deeper, where it still holds: `a_bucket_aggregation_under_a_keyword_terms_under_a_range_is_still_refused`, `a_filter_under_a_keyword_terms_under_a_range_is_still_refused`, `a_numeric_terms_under_a_keyword_terms_under_a_range_is_refused`, `an_inner_terms_of_an_unmapped_field_is_empty_and_a_numeric_one_deeper_is_refused` and `sub_aggregations_that_are_not_served_are_refused`.

Run locally: `cargo test -p oss-reader --lib`, `cargo test -p oss-node --all-features --test it`. Not run locally: coverage and mutation, which are left to CI.
