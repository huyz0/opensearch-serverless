# Stock shard wire, peer recovery and replicated syncs: verified

2026-12-28, on the branch of its PR.

- AC-1: `every_recorded_row_decodes_and_re_encodes` in crates/stock-wire/tests/recovery.rs passes over the 28 rows of crates/stock-wire/tests/fixtures/recovery.txt, written by `RecoveryRecordings.java` against the 3.10.0 jars of the rig's min distribution.
- AC-2: `every_recorded_recovery_and_sync_message_decodes_and_re_encodes`, `each_recorded_recovery_agrees_with_itself` and `recorded_checkpoint_syncs_answer_with_the_sent_checkpoint` in crates/stock-wire/tests/recovery_live.rs pass over the 66 frames of fixtures/stock-3.10.0/three-nodes.
- AC-3: `what_a_rust_source_sends_is_what_java_writes`, `what_a_rust_copy_answers_is_what_java_writes`, `a_start_names_its_nodes_and_files` and `a_handoff_carries_each_copy_s_checkpoints` in crates/stock-wire/tests/recovery.rs pass.
- AC-4: `recovery_actions_outside_the_port_are_refused_by_name` and `sync_actions_outside_the_port_are_refused_by_name` in crates/stock-wire/tests/recovery.rs; `retired_and_unknown_types_and_old_formats_are_refused_by_name`, `a_frame_with_a_bad_checksum_is_refused`, `a_frame_too_small_or_too_many_frames_are_refused` and `an_operation_shorter_than_its_frame_is_refused` in crates/stock-wire/src/replication/operation_tests.rs pass.
- AC-5: `a_cut_row_is_refused_not_misread` in crates/stock-wire/tests/recovery.rs and `a_declared_count_never_reserves_past_what_decodes` in crates/stock-wire/tests/recovery_alloc.rs pass.
- AC-6: `scripts/tree-checks.sh` and `cargo clippy -p oss-stock-wire --all-targets` pass.
