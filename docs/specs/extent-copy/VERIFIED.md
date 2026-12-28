# Extent copies: verified

- AC-1: `touching_and_overlapping_ranges_merge_and_gaps_and_keys_do_not`, `a_local_key_names_the_run` in crates/blob/src/copy/extent.rs
- AC-2: `ac4_a_copy_of_a_shared_blob_holds_only_the_named_bytes` in crates/blob/tests/it/shard_copy.rs, `ac3_an_extent_shorter_than_its_blob_copies_only_its_own_bytes` in crates/blob/tests/it/shard_copy_extents.rs
- AC-3: `ac4_a_range_inside_an_extent_is_served_locally_and_others_from_the_remote` in crates/blob/tests/it/shard_copy.rs, `a_held_extent_covers_ranges_inside_it_only` in crates/blob/src/copy/extent.rs
- AC-4: `ac4_a_copy_of_the_wrong_length_is_dropped_before_a_byte_is_served` in crates/blob/tests/it/shard_copy.rs
- AC-5: `ac5_a_delete_of_a_copied_key_removes_its_local_extents_too` in crates/blob/tests/it/shard_copy.rs
- AC-6: `the_bound_refuses_and_dropping_frees`, `empty_and_overflowing_extents_are_not_held_and_release_frees_one` in crates/blob/src/copy/extent.rs, `ac3_a_full_index_refuses_before_any_request`, `ac3_a_source_sending_more_than_the_extent_is_refused_and_leaves_nothing` in crates/blob/tests/it/shard_copy_extents.rs
- AC-7: `ac2_a_pack_extent_copies_from_a_peer_holding_only_that_extent`, `ac4_bytes_no_held_extent_covers_are_not_found_and_never_read` in crates/node/src/peer_blob/tests.rs

Seen red: `Extents::covering` planted to answer every range (`|| true`) fails `a_held_extent_covers_ranges_inside_it_only` and `ac4_bytes_no_held_extent_covers_are_not_found_and_never_read`; the length check before serving, removed, fails `ac4_a_copy_of_the_wrong_length_is_dropped_before_a_byte_is_served`.
