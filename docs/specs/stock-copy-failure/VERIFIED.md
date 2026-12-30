# Verified: a stock copy that fails while open is reported

- AC-1: `crates/node/src/stock/stock_shards/lost_tests.rs` `a_lost_copy_is_let_go_and_taken_once` and `losing_a_stale_slot_keeps_the_copy_opened_since`.
- AC-2: `crates/node/src/stock/stock_shards/replica_follow_tests.rs` `a_failed_reset_fails_the_copy_and_lets_it_go` and `a_replica_phase_that_fails_the_engine_lets_the_copy_go`; `replica_writes_tests.rs` `phases_for_another_copy_or_an_older_term_are_refused` (a refused document keeps the copy held).
- AC-3: `crates/node/src/stock/stock_shards/primary_broadcast_tests.rs` `a_primary_whose_flush_fails_its_engine_is_let_go`.
- AC-4: `crates/node/src/stock/data_plane/failed_tests.rs` `a_copy_lost_while_open_is_reported_failed_until_the_table_drops_it` and `the_thread_reports_a_copy_lost_while_open_with_no_new_state`.
- AC-5: `docs/specs/stock-copy-failure/rig_failure.py`, run on 2026-12-29 against the 3.10.0 min rig (`rig.py up --nodes 2`) with a debug member, printed `PASS copy-failure: the failed Rust primary was reported, stock-1 promoted, the member recovered a new copy counting 2500`. Its first run, before the flush path lost its copy, timed out with the Rust primary still started.
- Reviews: two independent code reviews said "merge after fixes"; the fixes (Java's `shard failure, reason [..]` message, losing by slot identity, no loss of a recovering replica, the recovery-source path, a run-loop test) were made and the rig case re-run on 2026-12-29: PASS.
