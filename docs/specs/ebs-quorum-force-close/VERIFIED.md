# Verified: closing an epoch that lost its seal quorum, on request

Tests: `cargo test -p oss-writer --test it quorum_log::force_close` (crates/writer/tests/it/quorum_log/force_close.rs) and `cargo test -p oss-node --all-features --lib quorum_peer::force`.

Planted faults:
- With `allowed` always answering `Ok`, four tests failed: the silent-peer refusal, the named-but-answering refusal, the no-answer refusal, and the AC-1 test.
- Without the own-copy rule, the AC-7 test failed.

- AC-1: `a_crash_and_two_lost_disks_close_on_request_once_the_silent_peer_is_named_lost`.
- AC-2: NOT-RUN: no booted node runs the quorum log in a test yet, so the route's flag check (crates/node/src/quorum_peer/force.rs, the request handler) is read, not run.
- AC-3: `a_replica_named_lost_that_answers_refuses_the_close` and `a_node_with_a_live_lease_is_refused_and_one_with_nothing_open_closes_nothing`.
- AC-4: `with_no_replica_answering_nothing_closes` and `a_forced_close_whose_survivor_holds_nothing_of_the_epoch_is_refused` (planted: without the check it failed).
- AC-5: `a_seal_quorum_makes_an_ordinary_close`.
- AC-6: the first forced try in `a_crash_and_two_lost_disks_close_on_request_once_the_silent_peer_is_named_lost`, and `a_slow_replica_answering_within_the_seal_timeout_counts_and_one_past_it_is_silent`.
- AC-7: `with_the_writers_own_copy_answering_nothing_acked_is_lost_and_the_writer_is_fenced`.
- AC-8: `an_answer_says_whether_acked_entries_may_be_lost`.
