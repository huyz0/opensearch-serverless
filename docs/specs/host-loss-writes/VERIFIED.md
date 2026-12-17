# Verified: writes recover from a lost host

Tests run in the cloud sandbox; the booted zone-stop measurements were made on the EBS branch, not repeated on main.

- AC-1: `a_peer_that_never_answers_its_handshake_is_unreached` and `a_request_sent_and_never_answered_is_a_timeout_not_unreached` in crates/transport/tests/wire/fake_peer.rs.
- AC-2: `only_a_forward_that_sent_nothing_is_marked_as_reaching_no_one` in crates/node/tests/roles/cluster_owner/not_sent.rs and `a_group_whose_owner_was_unreached_waits_for_the_new_owner` in crates/node/tests/write_hold.rs.
- AC-3: `a_call_given_up_ends_as_a_timeout_before_its_deadline`, `a_handshake_given_up_ends_unreached_before_its_deadline` and `a_call_waiting_for_room_gives_up_unreached` in crates/transport/tests/wire/fake_peer.rs.
- AC-4: `a_lapsed_owner_is_answered_as_gone_and_not_marked_departed` in crates/node/tests/roles/cluster_owner/not_sent.rs.
- AC-5: `a_waiting_forward_ends_as_a_timeout_once_the_owners_process_is_gone`, `a_live_owner_or_the_switch_off_waits_the_timeout_out` and `a_bulk_is_not_sent_to_an_owner_whose_lease_ran_out` in crates/node/tests/roles/forward_give_up.rs.
- AC-6: `a_lease_without_a_lifetime_writes_as_before_and_reads_renewal_from_the_readers_ttl`, `a_stamped_lifetime_round_trips_through_a_digest_and_decides_the_renewal_time`, `a_lifetime_that_is_not_a_positive_number_reads_as_not_said_and_a_repeat_is_refused` and `the_java_reads_every_newer_lease_and_keeps_its_expiry` in crates/format/tests/node_lease_lifetime.rs (`fixtures/node-leases/newer-parsed.txt` was recorded by running the shell's own `NodeLease` at `3920dc36` through `fixtures/node-leases/NodeLeases.java` on the EBS branch, commit 082dc148, 2026-12-14; not re-run here); `a_lease_stamped_longer_than_the_readers_ttl_is_judged_by_its_own_stamp` in crates/cluster/tests/leases/early.rs.
- AC-7: `the_switch_is_on_by_default_dynamic_and_followed` and `the_register_turns_the_switch_off_and_on_again` in crates/node/src/forward_lapse_tests.rs.
- AC-8: `a_socket_whose_call_timed_out_is_not_reused` `a_timed_out_socket_still_answers_the_calls_already_on_it` and `closing_a_dead_peer_reaches_its_retired_socket` in crates/transport/tests/wire/stale_socket.rs.
