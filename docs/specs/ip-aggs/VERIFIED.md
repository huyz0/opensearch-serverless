# Verified: ip field, terms and cardinality aggregations

- AC-1: `an_ip_field_is_bucketed_and_counted_by_address` (`crates/node/tests/server/boot_ip_search.rs`), over two shards
- AC-2: `an_ip_field_is_bucketed_and_counted_by_address`
- AC-3: `an_ip_field_is_bucketed_and_counted_by_address`
- AC-4: `bad_addresses_and_unserved_uses_are_refused`
- AC-5: `a_key_orders_as_its_bytes_and_writes_as_its_address` (`crates/reader/src/aggs/bucket/ip_keys.rs`)
- AC-6: `an_ip_and_a_keyword_field_count_their_values` (`crates/node/tests/server/boot_ip_search.rs`), over two shards, `a_value_count_counts_each_documents_distinct_values` (repeated and several values), and `a_value_count_of_a_keyword_field_counts_its_values_across_segments` (`crates/reader/src/aggs/metric/ordinal_values_tests.rs`); the refusal of its missing value in `fields_a_metric_cannot_read_fail_the_shard`

Seen red: before the change `bad_addresses_and_unserved_uses_are_refused` asserted that a `terms` over the `ip` field was refused as not supported, which is the answer the new aggregation test replaces.

Seen red (AC-6): `an_ip_and_a_keyword_field_count_their_values` failed with a 400 before the change, which refused a `value_count` of either field; the two reader tests that pinned that refusal now assert the count and the `missing` refusal.
