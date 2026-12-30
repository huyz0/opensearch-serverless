# Verified: stock copies found again after a restart

- AC-1: `crates/node/src/stock/stock_shards/shard_state_tests.rs` `a_java_state_file_reads` and `a_state_is_written_as_java_writes_it_but_for_the_smile_flags`.
- AC-2: `crates/node/src/stock/stock_shards/shard_state_tests.rs` `each_new_state_is_the_next_generation_and_the_older_ones_go`, `a_newest_state_that_does_not_read_is_an_error`, `damaged_files_are_refused_by_name` and `documents_missing_a_field_are_refused`.
- AC-3: `crates/node/src/stock/stock_shards/on_disk_tests.rs` `a_primary_restarted_here_is_answered_with_its_allocation_id_and_files`.
- AC-4: `crates/node/src/stock/stock_shards/on_disk_tests.rs` `a_primary_whose_files_do_not_open_is_answered_with_why` and `a_replica_writes_its_state_when_its_recovery_starts`.
- AC-5: `crates/node/src/stock/stock_shards/on_disk_tests.rs` `a_replica_writes_its_state_when_its_recovery_starts` and `crates/node/src/stock/stock_shards/promotion_tests.rs` `a_promoted_replica_fills_its_gaps_and_resyncs_its_copies` and `the_members_engine_resyncs_on_a_thread_of_its_own` (through the member's `Split`).
- AC-6: `crates/node/src/stock/stock_shards/on_disk_tests.rs` `a_state_that_cannot_be_written_fails_the_open`.
- AC-7: `crates/node/src/stock/data_plane/gateway_tests.rs` `a_stock_copy_on_the_members_disk_is_answered_from_it`.
- Reviews: two independent code reviews, "merge" and "merge after fixes". Fixed: the promotion through the member's `Split` wrote no state (now written in `promotion::promote`, tested through `Split`), replicas' files were not checked (Java checks every copy not open), a failed clean-up failed the copy, a crash's temporary file stayed, a read racing a clean-up, no test of a marked index with a disk present. Kept as risks: the listing under the copy's lock, copies written before this change.
- AC-8: `docs/specs/stock-gateway-restart/rig_restart.py`, run on 2026-12-29 against the 3.10.0 min rig (`rig.py up --nodes 2`) with a debug member, printed `PASS primary` and `PASS replica`; the restarted member logged `stock shard copy ready` for `rig-restart-primary`. `docs/specs/stock-recovery-source/rig_replicas.py` then passed all six cases on the same build.
