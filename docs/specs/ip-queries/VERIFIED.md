# Verified: ip field, queries and fetching

- AC-1: `an_ip_field_is_searched_by_address_block_set_and_range` (`crates/node/tests/server/boot_ip_search.rs`) and `a_cidr_block_counts_an_ipv4_prefix_on_its_four_bytes` (`crates/reader/src/ip_query_tests.rs`)
- AC-2: `an_ip_field_is_searched_by_address_block_set_and_range` and `terms_build_one_query_per_kind_and_a_union_of_both`
- AC-3: `an_ip_field_is_searched_by_address_block_set_and_range` and `an_excluded_bound_steps_to_the_next_address_and_carries`
- AC-4: `an_ip_field_is_fetched_as_its_canonical_text`
- AC-5: `bad_addresses_and_unserved_uses_are_refused` and `a_cidr_block_counts_an_ipv4_prefix_on_its_four_bytes`

Seen red: before the change the reader mapped `ip` as unsupported and refused every query on it; `an_ip_field_is_fetched_as_its_canonical_text` failed first on a request that combined `fields` with `docvalue_fields`, which the reader refuses, and was split.
