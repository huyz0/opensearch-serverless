# Stock engine core: verified

Translog slice, 2026-12-24, on the branch of the PR that adds crates/stock-engine.

- AC-1: `java_written_translogs_read_back_as_java_reads_them` in crates/stock-engine/tests/translog_java.rs.
- AC-2: `the_same_steps_write_the_same_bytes_as_java` in crates/stock-engine/tests/translog_java.rs.
- AC-3: `a_rust_written_translog_reads_in_java_as_in_rust` in crates/stock-engine/tests/translog_java.rs; rust-written.java.txt is Java 3.10.0's dump of the committed rust-written/ directory.
- AC-4: `java_written_translogs_read_back_as_java_reads_them` (torn-tail, damaged-checkpoint, damaged-operation), `every_flipped_bit_is_refused`, `every_flipped_bit_and_every_cut_is_refused` and `a_flipped_bit_a_short_frame_or_leftover_bytes_are_refused`.
- AC-5: `after_any_failed_write_and_a_power_loss_every_acknowledged_operation_is_recovered` and `a_failed_write_closes_the_translog` in crates/stock-engine/tests/translog_crash.rs. Seen red with the checkpoint written before the operations' fsync (budget 20: "translog-2.tlog is truncated") and with a generation deleted before the moved minimum was synced (budget 131: "translog ids must be consecutive").
- AC-6: `reopening_recovers_every_generation_and_refuses_another_translog`, `a_missing_generation_or_checkpoint_is_refused`, `a_commit_checkpoint_that_disagrees_is_refused`, `an_operation_newer_than_its_generation_term_is_corruption` and `a_next_generation_never_baked_into_the_checkpoint_is_deleted` in crates/stock-engine/tests/translog_behaviour.rs.
- AC-7: `rolling_an_empty_generation_of_the_same_term_does_nothing`, `trim_operations_drops_older_terms_above_the_sequence_number`, `trim_unreferenced_readers_keeps_what_the_safe_commit_needs` and `a_ranged_snapshot_filters_and_can_require_every_sequence_number` in crates/stock-engine/tests/translog_behaviour.rs; `size_and_file_count_retention_pick_the_oldest_generation_they_need`.
- AC-8: `sequence_numbers_made_durable_by_a_roll_or_snapshot_are_reported_by_the_next_sync` and `a_roll_that_fails_halfway_closes_the_translog` in crates/stock-engine/tests/translog_edges.rs.
