# Verified: meta-change-hint

- AC-1: `a_settings_write_and_a_registration_reach_the_hook` in crates/meta/tests/it/change_hook.rs.
- AC-2: `a_hint_round_trips_its_topic` and `an_empty_over_long_or_truncated_hint_is_refused` in crates/transport/src/actions/meta.rs.
- AC-3: `a_topic_runs_its_own_read_and_an_unknown_one_runs_none` and `a_malformed_hint_is_refused_without_a_read` in crates/node/src/meta_hint.rs.
- AC-4: `hints_inside_the_gap_cost_one_read_now_and_one_when_it_ends` in crates/node/src/meta_hint.rs.
- AC-6: `topics_are_bounded_and_a_name_the_wire_cannot_carry_is_refused` in crates/node/src/meta_hint.rs.
- AC-7: `a_change_reaches_its_own_stores_hook_and_a_lone_hook_hears_every_store` in crates/meta/tests/it/change_hook_scoped.rs.
- AC-5: `a_hint_makes_the_next_tick_read_what_a_peer_registered` in crates/node/src/ism_run/schedule_tests.rs.

Not covered here: the live three-node check over RustFS (reported in the thread).
