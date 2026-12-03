# Peer view: verification

- AC-1: `a_young_peer_view_is_taken_and_costs_no_request` (cluster, `tests/leases/peer_view.rs`).
- AC-2: `a_view_older_than_the_bound_is_not_taken` (cluster).
- AC-3: `the_digest_writer_always_reads_the_store` (cluster).
- AC-4: `a_pulled_view_keeps_the_age_of_its_store_read` (cluster).
- AC-5: `an_index_generation_older_than_the_one_held_is_refused` (cluster).
- AC-6: `an_expired_or_revoked_lease_in_a_pulled_view_is_dropped_and_a_long_list_refused` (cluster).
- AC-7: `an_idle_hour_with_peer_views_costs_what_the_table_says` (cluster, rows `lease.peer_view.idle.*`).
- AC-8: `a_view_round_trips_and_a_truncated_or_oversized_one_is_refused` (transport).
- AC-9: `a_peer_of_the_own_zone_is_chosen_first_and_never_this_node_or_a_revoked_one` and `the_handler_answers_the_view_it_holds_and_refuses_before_it_has_one` (node).
- AC-10: `a_node_taking_its_view_from_a_peer_reads_the_store_less` (node, `tests/server/boot_peer_view.rs`).
- AC-11: `the_lease_peer_view_is_on_by_default_follows_its_setting_and_refuses_a_bad_value` (node config).
- AC-12: `this_nodes_own_lease_is_in_the_adopted_view_and_it_is_not_reported_as_having_left` (cluster).
- AC-13: `a_member_that_died_naming_epochs_is_dead_in_the_adopted_view_not_missing` (cluster).
- AC-14: `a_view_that_is_not_newer_than_the_one_held_is_refused` and `a_clock_that_went_back_withholds_the_view_until_it_is_replaced` (cluster).
- AC-15: `a_repeated_or_malformed_id_in_a_pulled_view_is_dropped` (cluster).
- AC-16: `an_idle_hour_with_nodes_ticking_spread_over_the_period_costs_what_the_table_says` (cluster, row `lease.peer_view.idle.spread_others_gets_per_hour`).
