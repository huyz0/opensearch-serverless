# Verified: kept page cache

- AC-1: `the_kept_tier_is_off_by_default_needs_a_directory_and_names_its_store` in crates/node/src/boot/config/tests/resident.rs; `a_kept_identity_names_the_bucket_and_endpoint` in crates/node/src/boot/config/page_cache.rs
- AC-2: `a_restarted_node_serves_a_search_from_the_tier_it_saved` in crates/node/tests/it/cluster_suite.rs
- AC-3: `a_restarted_node_serves_a_search_from_the_tier_it_saved` in crates/node/tests/it/cluster_suite.rs (a restart under another base, and one with the setting off, load nothing); `a_kept_identity_names_the_bucket_and_endpoint` in crates/node/src/boot/config/page_cache.rs
- AC-4: `the_page_caches_counters_are_reported_as_numbers_beside_whether_demand_paging_works` in crates/node/src/nodes_stats.rs
