# Stream, task and clone verification

- AC-1: `stream_ops_stats_walk_and_change_detection`, `stream_ops_global_stats_and_invalid_inputs` and `stream_ops_shard_cursor_counts_backing_once` cover discovery, revision conflicts, nonzero committed lengths and pagination within a backing index.
- AC-2: `stream_ops_detach_and_guard_write_index` exercises refusal before publication, protection of the write index, retained data and unchanged rollover generation.
- AC-3: `stream_ops_require_admin` and `bounded_clone_and_rethrottle_require_admin` check route rules. `stream_ops_detach_and_guard_write_index` checks metered operations.
- AC-4: `rethrottle_owner_controls_a_live_background_task` and `rethrottle_delete_rejects_a_different_owner` check rate changes, task visibility, node and action matching and store counts.
- AC-5: `rethrottle_shared_debt_tracks_rates_and_wakes`, `rethrottle_interrupts_waiting_tasks` and `rethrottle_wakes_a_paced_walk_before_its_next_page` check pacing across slices, wakeups and live task behavior.
- AC-6: `bounded_clone_copy_budget_and_independent_target` checks source guard, byte ceiling, UUID and copied data. `bounded_clone_failed_copy_removes_only_its_target` exercises rollback.
- AC-7: `bounded_clone_snapshot_survives_source_snapshot_deletion` restores the clone after source deletion. `bounded_clone_rejects_moved_source_commits` checks rollback on changed commits.

Regression tests for all five families failed before registration. Run
`cargo test -p oss-node --features reader,writer,coordinator --lib --test server -- stream_ops data_stream_route rollover_route rethrottle by_query tasks_route reindex snapshot_restore snapshot_delete snapshot_take bounded_clone`.
Storage counts use the local emulator. See the [API limits](../../bounded-admin.md).
