# Verified: unit split mover

- AC-1: `a_pinned_shard_keeps_its_published_runs_readable_and_unpinning_lets_them_go`, `held_runs_list_what_a_pin_kept_then_what_is_unpublished`, `a_pin_lapses_after_its_time_and_reading_it_fails_until_it_is_unpinned`, `a_pin_lapses_once_the_log_writes_past_its_blob_bound`, `an_ended_epoch_holding_retained_runs_is_not_deleted_until_the_unpin`, `letting_go_of_a_lapsed_pin_leaves_a_later_pin_of_the_shard_as_it_is`, `a_pin_whose_time_passes_the_clock_never_lapses` in crates/writer/tests/it/node_log_pin.rs. The first two fail when a publish ignores the pin; the deletion test fails when an epoch holding retained runs counts as complete; the stale-unpin test fails when an unpin ignores which pin it lets go of.
- AC-2: `the_tail_routes_each_record_above_the_commit_to_its_half_once_and_skips_other_shards` and `a_failing_consumer_stops_the_read_with_its_reason`, `a_record_the_commit_holds_is_left_out_of_a_slice_that_also_holds_later_ones`, `a_record_outside_the_split_unit_stops_the_read` in crates/writer/tests/it/split_build/tail.rs; the request counts of both reads and of an empty one are asserted; the third test fails without the per-record checkpoint filter.
- AC-3: NOT-RUN: the mover, a later change.
- AC-4: NOT-RUN: the mover, a later change.
- AC-5: NOT-RUN: the mover, a later change.
- AC-6: NOT-RUN: the takeover skip, a later change.
- AC-7: NOT-RUN: measured with the mover.
