# Verified: a copy confirm timeout that grows with the bytes a holder must copy

Each planted fault named below was put in, seen to fail the tests named, and taken out. The deadline set to the round's (no extension) failed the AC-1, AC-3, AC-4, AC-6 and AC-9 tests at once.

- AC-1: `each_holder_waits_the_timeout_plus_its_own_bytes_at_the_pace_within_the_cap` in crates/node/src/copy_gate/tests/window.rs (4 MiB at 1 MiB/s: timeout + 4 s; the cap of 60 s; a 20 s budget below it) and `a_holder_waits_the_timeout_plus_its_bytes_at_the_pace_within_the_cap` in crates/node/src/copy_gate/window.rs. Red with the deadline set to the round's.
- AC-2: `unpaced_holders_are_waited_for_the_timeout_alone` in crates/node/src/copy_gate/tests/window.rs and `unpaced_holders_get_the_timeout_alone_and_the_hard_deadline_is_never_short` in crates/node/src/copy_gate/window.rs.
- AC-3: the second commit of `each_holder_waits_the_timeout_plus_its_own_bytes_at_the_pace_within_the_cap`: the holder sent the delta waits the timeout + 1 s, the restarted one sent the whole list exactly 4 s more.
- AC-4: `a_whole_list_resent_after_need_whole_is_waited_for_as_a_whole_list` in crates/node/src/copy_gate/tests/window.rs. Red with the deadline worked out once, before the resend.
- AC-5: `a_call_waits_for_a_slot_no_longer_than_the_rounds_timeout` in crates/node/src/copy_gate/tests/window.rs. Red (after 30 s) with the slot waited for until the extended deadline.
- AC-6: `a_substitute_keeps_the_first_rounds_deadlines` in crates/node/src/copy_gate/tests/window.rs (the substitute's deadline equals the first holder's, within the cap).
- AC-7: the compile-time assert beside `BARRIER` in crates/node/src/ebs_drain.rs, and `the_cap_is_the_timeout_settings_maximum` in crates/node/src/copy_gate/window.rs.
- AC-8: `the_gate_reads_the_holders_pace_as_they_read_it` in crates/node/src/copy_gate/config.rs. Red with the register read keeping the rate it had.
- AC-9: `a_drains_ask_is_extended_the_same_way_within_the_cap` in crates/node/src/copy_gate/tests/window.rs.
- AC-10: `a_holder_sent_more_than_the_timeout_covers_is_waited_for` in crates/node/tests/ebs_confirm_timeout_boot.rs (1.5 s timeout, 256 KiB/s pace, about 2 MiB of documents: the refresh publishes on its first try, with short, substitutes, resent_whole and busy at 0). Red with no extension: the refresh is refused.
- AC-11: `cargo test -p oss-node --all-features --test ebs_drain_boot --test ebs_copy_confirm_boot --test ebs_publish_after_copies_boot --test ebs_peer_reads_boot --test ebs_repair_boot --test ebs_opt_in_boot --test ebs_confirm_timeout_boot`.
