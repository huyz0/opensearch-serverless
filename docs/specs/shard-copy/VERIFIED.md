# Shard copy seam: verified

- AC-1: `ac1_copies_each_blob_once_and_a_second_copy_makes_no_source_get` in crates/blob/tests/it/shard_copy.rs, `ac1_a_copy_that_loses_the_race_for_its_key_counts_the_blob_present` in crates/blob/tests/it/shard_copy_faults.rs, `ac1_a_zero_length_blob_is_copied` in crates/blob/tests/it/shard_copy_extents.rs
- AC-2: `ac2_a_local_blob_of_another_length_is_replaced` in crates/blob/tests/it/shard_copy.rs
- AC-3: `ac3_a_mid_blob_source_error_leaves_no_local_object_and_a_retry_completes`, `ac3_a_source_shorter_than_declared_leaves_no_local_object`, `ac3_a_missing_source_blob_is_not_found_and_copies_nothing`, `ac3_a_streamed_create_refuses_a_taken_key_an_overlong_body_and_a_fill_error` in crates/blob/tests/it/shard_copy_faults.rs, `ac3_an_extent_shorter_than_its_blob_copies_only_its_own_bytes`, `ac3_a_source_sending_more_than_the_extent_is_refused_and_leaves_nothing`, `ac3_a_full_index_refuses_before_any_request` in crates/blob/tests/it/shard_copy_extents.rs
- AC-4: `ac4_a_range_inside_an_extent_is_served_locally_and_others_from_the_remote`, `ac4_a_copy_of_the_wrong_length_is_dropped_before_a_byte_is_served`, `ac4_a_sink_error_after_local_bytes_is_returned_not_retried_remotely` in crates/blob/tests/it/shard_copy.rs
- AC-5: `ac5_writes_registers_deletes_and_listings_reach_only_the_remote`, `ac5_a_delete_of_a_copied_key_removes_its_local_extents_too` in crates/blob/tests/it/shard_copy.rs
- AC-6: `ac6_a_paced_copy_waits_for_its_bytes_and_never_sends_early` in crates/blob/tests/it/shard_copy.rs, `a_rate_waits_until_the_bytes_are_due`, `idle_time_buys_at_most_one_second_of_credit` in crates/blob/src/copy/pace.rs
- AC-7: `a_64_mib_copy_streams_through_the_callers_buffer` in crates/blob/tests/shard_copy_peak.rs

Planted faults seen red before sign-off: a copier that ignores a present blob fails AC-1 and AC-3; a pace with no credit cap fails `idle_time_buys_at_most_one_second_of_credit`; a copier that holds the blob in a `Vec` fails AC-7 (peak 67,109,549 bytes against a 262,144 bound).
