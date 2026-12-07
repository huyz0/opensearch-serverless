# Local copies on a reader node: verified

- AC-1: `the_reader_store_is_unchanged_without_local_copies_and_wrapped_with_them` in crates/node/src/assemble_reader_store.rs, `copies_are_off_without_a_directory_and_have_their_defaults_with_one` in crates/node/src/boot/config/local_copy.rs
- AC-2: `copies_are_off_without_a_directory_and_have_their_defaults_with_one`, `a_directory_without_enough_bytes_or_beside_a_page_cache_tier_is_refused` in crates/node/src/boot/config/local_copy.rs
- AC-3: `ac3_a_copied_shard_is_read_from_disk_and_other_ranges_from_s3` in crates/node/src/local_copy/tests.rs, `an_opened_shard_is_copied_and_a_cold_reopen_reads_no_file_bytes_from_s3` in crates/node/src/search_local_copy_tests.rs
- AC-4: `ac4_copies_stop_at_the_bounds_with_no_request_and_reads_go_to_s3` in crates/node/src/local_copy/tests.rs, `the_byte_bound_refuses_and_every_way_of_forgetting_frees_bytes` in crates/blob/src/copy/extent.rs
- AC-5: `ac5_a_restart_holds_whole_extents_and_deletes_the_rest_with_no_request`, `only_the_spelling_of_a_local_key_parses` in crates/node/src/local_copy/tests.rs, `staged_files_a_crash_left_are_cleared_and_nothing_else` in crates/blob/tests/shard_copy_extents.rs
- AC-6: `ac6_a_reopen_queues_nothing_and_makes_no_request`, `ac6_a_full_queue_drops_the_batch_without_blocking`, `ac6_an_extent_a_larger_held_one_covers_is_not_queued` in crates/node/src/local_copy/tests.rs
- AC-7: `an_opened_shard_is_copied_and_a_cold_reopen_reads_no_file_bytes_from_s3` in crates/node/src/search_local_copy_tests.rs
- AC-8: `ac8_a_failed_extent_is_not_queued_again_for_a_while_and_others_still_copy`, `ac8_closing_stops_the_worker_at_its_next_extent` in crates/node/src/local_copy/tests.rs

Seen red: `LocalCopies::reader_store` planted to return the remote store unwrapped fails `ac3_a_copied_shard_is_read_from_disk_and_other_ranges_from_s3`, `ac5_a_restart_holds_whole_extents_and_deletes_the_rest_with_no_request` and `an_opened_shard_is_copied_and_a_cold_reopen_reads_no_file_bytes_from_s3`. The covering filter planted back to an exact match fails `ac6_an_extent_a_larger_held_one_covers_is_not_queued`; the worker's stop check and failure memory, removed, fail `ac8_closing_stops_the_worker_at_its_next_extent` and `ac8_a_failed_extent_is_not_queued_again_for_a_while_and_others_still_copy`.
