# Verified: ip field, mapping and indexing

- AC-1: `an_address_is_its_sixteen_bytes` (`crates/doc/tests/it/ip.rs`)
- AC-2: `text_that_is_not_an_address_fails_or_is_ignored`
- AC-3: `the_field_holds_a_point_and_a_sorted_set_doc_value`
- AC-4: `the_mapping_reads_and_writes_the_ip_parameters`
- AC-5: `text_that_is_not_an_ip_literal_is_refused` and `ipv6_is_written_with_its_longest_zero_run_compressed` (`crates/doc/src/ip_tests.rs`)

Seen red: before the change the mapping refused `ip` as unsupported, so every test in `tests/ip.rs` failed at the mapping.
