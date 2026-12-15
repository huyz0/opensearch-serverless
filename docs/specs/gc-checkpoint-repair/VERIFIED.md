# Standalone shard checkpoint retirement

- AC-1: `checkpoint_capture_uses_bounded_scratch_and_retries_reservation`, `checkpoint_rejects_packs_and_unreadable_records` and `checkpoint_lost_responses_recover_only_for_the_same_operation`.
- AC-2: `checkpoint_retired_before_reclaim`, `checkpoint_retirement_wins_over_a_delayed_acquisition`, `checkpoint_delete_failure_after_retirement_is_retryable`.
- AC-3: `checkpoint_hold_survives_restart_and_releases_only_its_generation`, `checkpoint_holds_leave_capacity_for_garbage_and_restart_grace` and `checkpoint_unrelated_deletion_leaves_capture_available`.
- AC-4: `checkpoint_acquisition_wins_between_read_and_retirement`, `checkpoint_dry_run_and_failed_retirement_preserve_the_batch`, `checkpoint_rejects_packs_and_unreadable_records` and `checkpoint_abandoned_reservation_does_not_block_gc`.
- AC-5: `checkpoint_request_budget_and_absent_slot`, `checkpoint_retired_before_reclaim` and `a_sweep_is_one_register_read_a_listing_and_a_delete_batch` (emulator).
- AC-6: `a_node_reads_the_register_once_at_start`, `a_node_with_no_register_takes_the_defaults` and `checkpoint_guard_blocks_deletion_on_corrupt_slot`.

The restart test recreates sweep memory against the same emulator. The scope
excludes node packs, index purge and mixed-version deployments. No scale or
production latency measurement is claimed.
