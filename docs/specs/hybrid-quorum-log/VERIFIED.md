# Verified: quorum write log for hybrid indices (spike)

- AC-1: `the_storage_mode_is_hybrid_until_ebs_is_built_and_the_gate_takes_three_modes` in `crates/node/src/create_settings.rs` (values, 400, static) and `a_create_names_the_quorum_log_only_where_the_fleet_writes_one` in `crates/node/src/write_log.rs` (501 without the quorum log); the booted AC-3 test creates through the API with the quorum log on.
- AC-2: `a_hybrid_index_with_the_quorum_write_log_is_quorum_logged_and_keeps_the_hybrid_gate` in `crates/node/src/descriptor_routes_write_log_tests.rs`
- AC-3: `a_hybrid_index_on_the_quorum_log_acks_there_and_publishes_to_the_object_store` in `crates/node/tests/hybrid_quorum_log_boot.rs`; with the routing change reverted it failed (no quorum writer landed a window).
- AC-4: `a_killed_writers_acked_hybrid_writes_are_replayed_from_the_quorum_log` in `crates/node/tests/hybrid_quorum_log_boot.rs`; failed the same way with the routing reverted.
- AC-5: `the_same_load_on_the_s3_log_and_the_quorum_log` in `crates/node/tests/hybrid_quorum_log_measure.rs`, run by hand; figures in RESULTS.md (cross-zone bytes estimated, not counted on the wire).
