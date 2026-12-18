# Membership seeds: verification

- AC-1: `a_joiner_that_never_read_the_fleet_takes_a_seeds_view_then_writes_the_digest_from_the_store` (cluster, `tests/leases/peer_view_joiner.rs`).
- AC-2: `an_address_known_before_its_node_is_identified_by_its_handshake` (transport, `tests/wire/identify.rs`).
- AC-3: `a_list_is_read_with_the_default_port_and_bad_entries_refused` (node, `src/boot/config/membership_seeds.rs`), `the_seeds_provider_is_chosen_by_name_and_its_seed_hosts_read_and_bad_ones_refused` (node config), `the_seeds_provider_in_the_register_is_kept_without_a_warning` (node, `src/boot/persisted_membership_tests.rs`).
- AC-4: `seeds_are_asked_in_turn_from_the_rolled_one_and_a_name_is_resolved`, `a_resolution_running_blocks_its_own_host_only_and_a_late_one_is_no_answer`, `rounds_with_no_view_wait_longer_each_time_and_an_answer_clears_the_wait` (node, `src/lease_view/seeds.rs`).
- AC-5: `a_seeded_joiner_takes_its_first_view_from_a_seed_not_the_store` (node, `tests/server/boot_seeds.rs`): 4 GETs seeded against 10 reading the store, seven runs alike.
- AC-6: `it_polls_nothing_and_is_found_by_its_name` (cluster, `src/provider/seeds.rs`), `the_blob_store_is_a_bootstrap_seam_and_membership_a_cluster_one` (node, `src/boot/seams.rs`).
