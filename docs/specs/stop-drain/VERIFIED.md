# Verified: a stopped node drains before it retires

Tests run in the cloud sandbox.

- AC-1: `a_wait_of_zero_leaves_the_node_ready_and_tells_no_plugin` in crates/node/src/lifecycle/stop_tests.rs.
- AC-2: `a_ready_node_drains_once_and_waits_the_whole_wait` in crates/node/src/lifecycle/stop_tests.rs and `a_stop_drain_answers_not_ready_and_keeps_serving_for_its_wait` in crates/node/tests/server/boot_retire.rs.
- AC-3: `a_node_drained_before_the_stop_waits_only_what_is_left` in crates/node/src/lifecycle/stop_tests.rs.
- AC-4: `a_node_still_warming_does_not_wait` in crates/node/src/lifecycle/stop_tests.rs.
- AC-5: `a_node_reads_the_register_once_at_start` and `a_node_with_no_register_takes_the_defaults` in crates/node/src/boot/persisted_tests.rs.
- AC-6: `the_binary_drains_on_sigterm_and_not_on_sigint` in crates/node/tests/server/boot_retire.rs.
