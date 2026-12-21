# Verified

- AC-1: `a_read_finds_the_heads_of_the_uuid_one_get_a_shard`
- AC-2: `a_head_is_deleted_only_at_the_generation_read`
- AC-3: `delete_all_of_removes_only_the_uuids_heads_and_counts_them`
- AC-4: `a_release_clears_the_owner_and_keeps_the_term`
- AC-5: `a_capture_in_progress_pins_every_shard`, `a_view_of_another_index_pins_nothing`
- AC-6: `a_delete_removes_the_descriptor_heads_and_unowned_bytes`
- AC-7: `a_shard_a_point_in_time_names_keeps_its_bytes`
- AC-8: `an_owned_shard_waits_for_the_drain`
- AC-9: `a_missing_index_is_404_and_several_names_are_refused`
- AC-10: `scripts/tree-checks.sh` runs without the script; its self-test and gate rows are removed. Seen: `scripts/tree-checks.sh` green
- AC-11: `an_index_a_snapshot_names_keeps_its_bytes_and_another_is_purged`, `without_the_snapshot_reading_a_delete_purges_what_a_snapshot_names`, `a_released_snapshot_names_nothing_and_a_retried_drain_frees_the_bytes`, `a_store_that_fails_while_reading_the_snapshots_refuses_the_purge_as_a_store_error`, `a_delete_that_reads_the_snapshots_costs_what_the_budget_says`
- AC-12: `a_delete_fits_a_request_pool_smaller_than_six_largest_registers` (answered 429 in flight before the change), `a_descriptor_larger_than_the_first_buffer_still_deletes_for_one_read_more`, `an_alias_larger_than_the_first_buffer_still_lets_go_of_a_deleted_member`, `a_point_in_time_larger_than_the_first_buffer_pins_only_its_own_shards` (the last three red with growth planted off), `a_growth_the_pool_refuses_before_the_delete_answers_429_and_deletes_nothing`, `a_growth_the_pool_refuses_after_the_delete_leaves_the_alias_and_still_answers_200` (429 with a refused growth failing the alias detach), `a_buffer_shorter_than_the_value_is_reported_as_short_on_every_backend` and the state conformance check in `crates/blob/src/state/conformance/bounds.rs` (each red with one store's reason changed), `a_record_that_does_not_fit_grows_the_buffer_sixteenfold_up_to_the_ceiling`, `only_a_buffer_too_short_for_a_record_is_short`
