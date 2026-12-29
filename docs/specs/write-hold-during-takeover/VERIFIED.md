# Verified: write hold during takeover

Tests run in the cloud sandbox on the in-memory emulator; timings are provisional. AC-2, AC-3 and AC-5 were seen failing with the hold forced off.

- AC-1: `with_no_window_a_group_that_reached_no_one_fails_at_once` in crates/node/tests/it/write_hold.rs.
- AC-2: `with_a_window_a_group_that_reached_no_one_waits_for_the_new_owner` in crates/node/tests/it/write_hold.rs.
- AC-3: `a_window_that_ends_fails_the_group_within_the_window_and_one_pause` in crates/node/tests/it/write_hold.rs.
- AC-4: `a_refused_connect_with_the_lease_standing_says_nothing_was_delivered` in crates/node/tests/roles/cluster_owner.rs.
- AC-5: `a_failure_that_may_have_been_applied_is_never_sent_again` in crates/node/tests/it/write_hold.rs.
- AC-6: `the_registers_window_is_put_in_force_and_its_removal_returns_the_default` and `a_window_out_of_bounds_keeps_the_one_in_force` in crates/node/src/writer/hold.rs.
- AC-7: `a_killed_owner_with_the_hold_off_and_on` in crates/node/tests/it/write_hold_fault.rs, run by hand, emulator with request latency, debug profile, provisional: hold off 189 writes, 6 failed, the last failure 1.55 s after the kill (early revoke on); hold 30 s 177 writes, 0 failed, slowest answer 2.17 s. One run each; not run on RustFS, which the repo keeps for S3-compat checks, not scale or timing. Second run, store requests the whole cluster made over the 30 s watch (writes plus background renewals): hold off 686 for 194 writes, hold 30 s 657 for 173 writes; same shape (6 failed, last at 1.67 s; 0 failed, slowest 2.64 s). The test now asserts the hold adds no more than a tenth plus 20 requests. A frozen owner is not retried by design (`a_failure_that_may_have_been_applied_is_never_sent_again`).
- AC-8: `a_node_holds_no_more_groups_than_its_cap_and_fails_the_rest_at_once` in crates/node/tests/it/write_hold.rs (seen failing with the cap bypassed) and `a_node_holds_no_more_groups_than_it_may_and_a_place_is_given_back` in crates/node/src/writer/hold.rs.
- AC-16: `a_node_on_a_register_never_written_holds_writes_for_the_default_window` in crates/node/tests/follow_settings.rs, seen failing (0 ns) with the hold applied only on a newer register.
