# Verified: `_search_shards`

Run on 2026-12-02 in a Linux sandbox: `cargo test -p oss-node --all-features --test search_shards` (3 passed, three runs), seen red with the `_shards:` filter removed (AC-2) and with shards sorted by index first (AC-1); before the route existed every request answered 404. `cargo test -p oss-node --all-features --test server boot_security_dls` passes; its first version expected `read` to hold the listing and failed with 403, which is stock's answer, so the test was corrected.

- AC-1: `every_shard_of_the_indices_is_a_started_primary_on_no_node` in crates/node/tests/it/search_shards.rs
- AC-2: `every_shard_of_the_indices_is_a_started_primary_on_no_node` in crates/node/tests/it/search_shards.rs
- AC-3: `a_missing_name_is_skipped_and_what_is_not_served_is_refused` in crates/node/tests/it/search_shards.rs
- AC-4: `listing_reads_only_descriptors` in crates/node/tests/it/search_shards.rs
- AC-5: `an_unrestricted_identity_is_unchanged_and_an_include_list_shows_only_its_fields` in crates/node/tests/server/boot_security_dls.rs
- AC-5: `a_dls_identity_is_refused_the_routes_that_cannot_carry_the_filter` in crates/node/tests/server/boot_security_dls.rs
