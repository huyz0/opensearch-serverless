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

Sequence-number slice, 2026-12-24:

- AC-9: `simple_primary_processed`, `simple_overflow_drops_passed_sets`, `any_order_of_marks_reaches_the_same_checkpoint`, `lazy_initialization_allocates_one_set` and `a_checkpoint_or_max_below_no_ops_is_refused` in crates/stock-engine/src/seqno/local_checkpoint_tests.rs.
- AC-10: `java_written_leases_read_back_and_write_the_same_bytes`, `a_lease_refuses_what_java_refuses`, `leases_refuse_a_bad_term_version_or_repeated_id` and `supersedes_by_term_then_version` in crates/stock-engine/src/seqno/retention_lease_tests.rs.
- AC-11: `the_global_checkpoint_is_the_least_in_sync_local_checkpoint`, `a_copy_behind_the_global_checkpoint_waits_and_holds_it`, `copies_the_cluster_manager_drops_are_forgotten`, `a_replica_mirrors_the_cluster_manager_without_checkpoints` and `marking_in_sync_is_refused_off_a_primary_or_for_the_wrong_copy` in crates/stock-engine/src/seqno/replication_tests.rs; `a_relocation_hands_the_checkpoints_to_the_target` in crates/stock-engine/src/seqno/replication_handoff_tests.rs. Every step checks Java's `invariant()`, the recomputed replication group included.
- AC-12: `a_gone_copys_lease_waits_for_the_period_while_copies_start`, `a_gone_copys_lease_expires_at_once_when_every_copy_started`, `a_gone_copys_lease_retaining_too_much_history_expires_at_once`, `leases_of_assigned_copies_never_expire` and `peer_recovery_leases_are_created_for_the_sole_primary_and_renewed` in crates/stock-engine/src/seqno/replication_leases_tests.rs.
