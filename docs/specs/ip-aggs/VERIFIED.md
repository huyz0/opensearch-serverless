# Verified: ip field, terms and cardinality aggregations

- AC-1: `an_ip_field_is_bucketed_and_counted_by_address` (`crates/node/tests/server/boot_ip_search.rs`), over two shards
- AC-2: `an_ip_field_is_bucketed_and_counted_by_address`
- AC-3: `an_ip_field_is_bucketed_and_counted_by_address`
- AC-4: `bad_addresses_and_unserved_uses_are_refused`
- AC-5: `a_key_orders_as_its_bytes_and_writes_as_its_address` (`crates/reader/src/aggs/bucket/ip_keys.rs`)

Seen red: before the change `bad_addresses_and_unserved_uses_are_refused` asserted that a `terms` over the `ip` field was refused as not supported, which is the answer the new aggregation test replaces.
