# Verified: a node assembled from its roles

- AC-1: `every_route_family_is_registered_on_the_one_listener` in crates/node/tests/server/assemble.rs
- AC-2: `the_role_is_the_one_the_routes_write_through_and_the_timer_publishes_it` in crates/node/tests/server/assemble.rs
- AC-3: `the_pit_buffer_is_charged_to_the_request_body_pool` in crates/node/tests/server/assemble.rs
- AC-4: `a_budget_with_no_open_indexes_is_refused` in crates/node/tests/server/assemble.rs
- AC-5: `the_janitor_timer_sweeps_the_shards_the_node_holds` in crates/node/tests/server/assemble.rs
- AC-6: `a_janitor_set_to_a_dry_run_counts_and_deletes_nothing` in crates/node/tests/server/assemble.rs
- AC-7: `a_stop_sent_before_the_wait_does_not_wait_out_the_interval` and `an_unstopped_timer_can_reach_its_next_tick` in crates/node/src/writer/janitor_timer.rs exercise the same wait called by the worker. The former failed on the previous wait after 60 seconds; timing controls and final qualification belong to [the shutdown-wait report](../../test-shutdown-wait-measurements.md).
