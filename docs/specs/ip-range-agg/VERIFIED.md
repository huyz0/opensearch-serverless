# Verified: ip_range aggregation

- AC-1: `an_ip_range_counts_addresses_in_ranges_and_blocks` (`crates/node/tests/server/boot_ip_search.rs`) and `ranges_sort_by_bounds_and_are_keyed_by_them_or_their_block` (`crates/reader/src/aggs/bucket/ip_range_parse_tests.rs`)
- AC-2: `an_ip_range_counts_addresses_in_ranges_and_blocks`
- AC-3: `an_ip_range_counts_addresses_in_ranges_and_blocks`
- AC-4: `bad_bodies_are_refused_with_the_javas_messages`
- AC-5: `a_bucket_writes_its_key_unless_keyed_then_its_bounds`

Seen red: the order test failed first on an expectation that put a range open at both ends before one open only below; `RANGE_COMPARATOR` puts a missing `to` last, so the expectation was wrong and was corrected. The end-to-end test failed first because `ip_range` was not admitted as a bucket that holds sub-aggregations, then because a field of another type failed on its range query before the type check.
