# Verified: ip field, sorting

- AC-1: `an_ip_field_sorts_by_its_bytes_and_pages_after_an_address` (`crates/node/tests/server/boot_ip_search.rs`), over two shards
- AC-2: `an_ip_field_sorts_by_its_bytes_and_pages_after_an_address`
- AC-3: `an_ip_field_sorts_by_its_bytes_and_pages_after_an_address` and `bad_addresses_and_unserved_uses_are_refused`
- AC-4: `bad_addresses_and_unserved_uses_are_refused`

Seen red: before the change `bad_addresses_and_unserved_uses_are_refused` asserted that a sort on the field was refused as not supported, the answer these tests replace.
