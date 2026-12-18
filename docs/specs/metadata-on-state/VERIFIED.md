# Metadata on the state store: verified

- AC-1: `put_creates_then_replaces_and_remove_takes_any_generation`, `a_value_over_the_small_read_buffer_is_still_replaced_and_removed`, `a_register_that_keeps_moving_ends_in_an_error_not_a_loop`, `a_conflict_that_names_the_generation_is_swapped_from_without_a_read`, `a_failed_read_is_the_callers_error` in crates/blob/tests/state_shaped.rs
- AC-2: `on_the_bucket_each_is_the_one_request_the_direct_call_makes`, `metered_counts_put_as_a_swap_and_remove_as_a_delete_and_passes_them_on`, `metered_over_a_register_backend_counts_each_step_of_the_default` in crates/blob/tests/state_shaped.rs
- AC-3: `the_catalog_on_a_state_store_answers_as_on_the_bucket_with_no_request_to_it`, `with_conditional_deletes_too` in crates/meta/tests/descriptors/catalog_on_state.rs
- AC-4: `the_catalog_on_a_state_store_answers_as_on_the_bucket_with_no_request_to_it`, `with_conditional_deletes_too` (state operations equal bucket requests plus 3 and 1)
- AC-5: `cargo test -p oss-meta`: 349 descriptor-suite tests pass, request counts unchanged
- AC-6: `heads_on_a_state_store_answer_as_on_the_bucket_with_none_in_it` in crates/cluster/tests/leases/heads_on_state.rs
- AC-7: `a_publish_swaps_the_commit_register_in_state_and_puts_only_segments`, `a_takeover_settles_a_head_held_in_state`, `bucket_registers_live_in_state` in crates/writer/tests/it/registers_on_state.rs
- AC-8: `cargo test -p oss-cluster -p oss-writer`: every test passes (16 binaries)
- AC-9: `a_point_in_time_reads_commits_from_its_register_store`, `a_snapshot_capture_reads_commits_from_its_register_store`, `the_commit_readers_follow_the_catalogs_register_store`, `a_snapshot_restore_lands_the_commit_in_its_register_store` in crates/meta/tests/descriptors/registers_on_state.rs; the restore test failed with `SnapshotRestorer::with_state` planted as a no-op
- AC-10: `a_publish_swaps_the_commit_register_in_state_and_puts_only_segments` in crates/writer/tests/it/registers_on_state.rs
- AC-11: `a_sweep_reads_the_commit_from_the_register_store_it_is_given`, `a_checkpoint_captures_the_commit_from_the_register_store_it_is_given` in crates/janitor/tests/gc/registers.rs
- AC-12: `cargo test -p oss-meta -p oss-janitor -p oss-writer --all-features`: every binary passes (355 descriptor-suite tests, 564 writer integration tests); `cargo test -p oss-node --all-features --test dead_logs` 2 pass, `--lib writer::` 82 pass
- AC-13: `registers_held_elsewhere_are_read_there` in crates/writer/tests/it/pack_commit_refs.rs; the file's request-count test (`2` whole GETs, `2` ranged) passes unchanged
- AC-14: `an_orphans_commit_register_held_elsewhere_goes_with_its_blobs`, `a_dry_run_leaves_a_commit_register_held_elsewhere` in crates/janitor/tests/orphans/registers.rs; failed with the removal planted on dry runs only
- AC-15: `deleting_an_index_removes_its_commits_from_the_register_store` in crates/meta/tests/descriptors/registers_on_state.rs; failed with the descriptor store's flag for registers held elsewhere planted false
- AC-16: `a_shard_opens_from_registers_held_elsewhere` in crates/reader/tests/it/registers_held.rs (failed with the register store planted as ignored); `a_register_held_elsewhere_is_read_whole_past_the_first_read_and_framed` in crates/reader/src/shard_files/tests.rs
- AC-17: `a_split_restores_its_source_from_the_register_store_it_is_given` in crates/writer/tests/it/split_build/limits.rs
- AC-18: `the_count_reads_the_catalogs_register_store` in crates/node/src/ism_counts/tests.rs
