# Verified: a writer restarted on its own disk closes its stuck epoch itself

Rig tests in crates/writer/tests/it/quorum_log/own_force_close.rs, run with `cargo test -p oss-writer --all-features --test it quorum_log::own_force_close` (11 passed); the whole writer suite passed (889), and the node library (2,356).

- AC-1: MET: `a_restart_on_its_own_disk_with_both_peers_rebuilt_closes_at_its_own_last_entry`, `a_restart_on_its_own_disk_with_both_peers_silent_closes_too_and_the_old_process_is_fenced`, `a_silent_peer_with_a_live_lease_is_waited_for`. Red with the own copy's proof never accepted; the last red with the live-lease check removed.
- AC-2: MET: `with_its_own_copy_rebuilt_or_a_peer_answering_alone_nothing_is_forced`, `an_own_copy_answering_with_another_incarnation_proves_nothing`. The second red with the incarnation check removed.
- AC-3: MET: `a_seal_quorum_closes_as_ever_and_an_empty_own_copy_closes_empty`. Red with the own copy's proof never accepted (the empty close).
- AC-4: MET: `an_epoch_this_process_ended_is_never_forced`, `a_take_of_its_own_log_leaves_this_process_s_epoch_open`. The first red with the previous-process check removed.
- AC-5: MET: `a_take_of_its_own_log_replays_every_acked_record_from_its_own_copy`. Red with the own copy's proof never accepted, and with the forced close not reported.
- AC-6: MET: `a_restarted_writer_taking_no_write_closes_its_previous_epoch_at_upkeep`, `an_upkeep_close_waits_for_a_live_peer_and_backs_off`. The first red with the upkeep call removed; the second red with the backoff check removed, and with the done flag never set. On kind (provisional): a writer held down while both peers of its open epoch got new disks closed that epoch after restarting with no write (its forced-close counter at 1, register showing the epoch closed at entry 382), and the shard another node could not replay took writes again.
