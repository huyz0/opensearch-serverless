# Plugin switches persisted in the cluster register: verified

Run on 2026-12-02 in a Linux sandbox: `cargo test -p oss-node --all-features --lib boot::persisted` (11 passed). AC-1, AC-2 and AC-6 were first seen to fail with `over` passing the environment through unchanged.

- AC-1: `a_moved_variable_in_the_environment_is_ignored_and_named`
- AC-2: `the_register_sets_a_moved_knob_whatever_the_environment_says`
- AC-3: `a_value_the_setting_refuses_takes_the_default_and_is_named`
- AC-4: `what_did_not_move_is_still_read_from_the_environment`
- AC-5: `each_moved_knob_is_registered_and_its_default_is_the_environments`
- AC-6: `a_node_reads_the_register_once_at_start`, `a_node_with_no_register_takes_the_defaults`, `a_register_that_cannot_be_read_stops_the_start`, `the_environments_refusal_stops_the_start`
- AC-7: `the_lease_lifetime_is_read_from_the_register_at_start`, seen to fail with `OSS_LEASE_TTL_MS` not moved
- AC-8: `a_lease_lifetime_under_three_seconds_is_refused_from_the_register`, seen to fail with the floor at 3 ms
