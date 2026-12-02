# Membership provider: verification

- AC-1: `it_lists_nothing_reports_no_change_and_declares_no_period` (cluster) and `a_provider_with_no_period_gets_no_loop` (node).
- AC-2: `changes_inside_the_gap_coalesce_into_one_refresh_when_it_ends` and `ten_thousand_changes_allow_at_most_a_refresh_a_second_plus_one` (cluster).
- AC-3: `a_named_lease_the_index_does_not_list_is_live_and_costs_one_read` and `a_name_the_index_lists_or_repeats_costs_nothing_extra` (cluster, `tests/leases/provider.rs`).
- AC-4: `a_missing_lease_changes_nothing_and_its_address_is_never_in_the_view`, `a_name_that_is_not_a_node_id_is_dropped_before_any_request` (cluster) and `an_invalid_node_id_is_dropped` (trigger).
- AC-5: `a_missing_lease_is_read_again_after_one_two_and_four_seconds_then_held_out`, `a_held_out_candidate_listed_again_starts_nothing_until_the_minute_ends`, `a_candidate_already_waiting_is_not_restarted` (cluster) and `a_candidate_with_no_lease_is_retried_three_times_and_then_left_alone` (node).
- AC-6: `more_candidates_than_the_bound_keep_the_first_ones` and `held_out_never_exceeds_the_bound` (cluster).
- AC-7: `a_poll_that_errors_changes_nothing_and_the_period_goes_on`, `an_empty_list_refreshes_once_naming_no_one` and `a_failed_refresh_counts_as_a_miss_not_a_storm` (node).
- AC-8: `a_missing_lease_changes_nothing_and_its_address_is_never_in_the_view` (cluster).
- AC-9: `it_polls_once_a_period_and_clamps_the_period` (node).
- AC-10: `an_hour_of_polls_with_no_change_makes_no_blob_request` (cluster, row `membership.poll.requests`; node: the same hour through the loop) and `a_named_lease_the_index_does_not_list_is_live_and_costs_one_read` (row `membership.join.extra_gets`, with 0 LIST asserted).
- AC-11: `the_membership_provider_defaults_to_the_leases_and_two_seconds` and `an_unknown_membership_provider_or_a_period_outside_bounds_is_refused` (node config).
- AC-12: `an_idle_hour_costs_what_the_table_says` (cluster), unedited.
