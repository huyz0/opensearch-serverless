# Verified: dynamic-commit-and-painless-limits

- AC-1: `the_registers_age_is_put_in_force_and_its_removal_returns_the_default`, `an_age_out_of_bounds_keeps_the_one_in_force` and `an_age_under_two_commit_periods_keeps_the_one_in_force` in crates/node/src/writer/publishing/checkpoint_age.rs
- AC-2: `the_checkpoint_variable_is_never_read_whatever_it_says` in crates/node/src/boot/config/commit_tests.rs; the warning in `the_commit_switches_are_read_from_the_register_and_their_variables_ignored` in crates/node/src/boot/persisted_tests.rs
- AC-3: `a_register_with_no_limit_names_the_defaults`, `each_limit_set_is_the_one_in_force`, `a_value_out_of_bounds_keeps_the_limit_in_force` and `the_bounds_reach_at_most_the_engine_defaults` in crates/node/src/painless_setting.rs; `the_switch_sets_the_statement_limits_and_lifts_them` in crates/search/src/painless_switch.rs
- AC-4: `a_running_node_follows_the_checkpoint_age_and_the_painless_limits` in crates/node/tests/follow_settings.rs (seen red, timing out, with the snapshot's settings not applied)
- AC-5: `a_node_starts_with_what_the_register_names_and_follows_it_with_the_overlay_off` in crates/node/tests/follow_settings.rs (seen red, the node at 60 s, with the settings not applied)
- AC-6: `the_commit_switches_cost_no_more_than_the_defaults` in crates/node/tests/commit_cost.rs
- AC-7: `the_commit_switches_are_read_from_the_register_and_their_variables_ignored` and `each_moved_knob_is_registered_and_its_default_is_the_environments` in crates/node/src/boot/persisted_tests.rs
- AC-8: `commit_logging_and_opening_are_on_by_default_and_logging_needs_staging` and `opening_from_logged_commits_needs_logging` in crates/node/src/boot/config/commit_tests.rs; the register case in `the_commit_switches_are_read_from_the_register_and_their_variables_ignored`
- AC-9: `a_checked_update_judges_the_merged_result_and_writes_nothing_it_refuses` in crates/meta/tests/it/descriptors/cluster_config.rs
- AC-10: `a_switch_left_on_without_its_companion_is_refused` in crates/writer/src/publish/staging.rs; `a_commit_switch_left_on_without_its_companion_is_400_and_writes_nothing` in crates/node/tests/it/cluster_commit_switches.rs (seen red, 200, with the route's check removed; and red, 400 on an unrelated key, with the check run on every update)
- AC-11: `the_commit_switches_cost_no_more_than_the_defaults` in crates/node/tests/commit_cost.rs (seen red, the Off mode starting staged at 60 s, with the rig reading only its variables)
