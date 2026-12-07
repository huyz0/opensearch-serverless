# Peer blob copy: verified

- AC-1: `a_request_round_trips_and_an_oversized_one_is_refused`, `a_request_with_a_length_past_32_bits_is_malformed`, `every_answer_round_trips`, `an_answer_with_more_bytes_than_asked_or_an_unknown_outcome_is_refused` in crates/transport/src/actions/blob.rs
- AC-2: `ac2_a_relay_copy_from_a_peer_is_byte_for_byte_with_one_call_per_chunk` in crates/node/src/peer_blob/tests.rs
- AC-3: `ac3_ranged_reads_missing_keys_ranges_past_the_end_and_head`, `ac3_a_chunk_is_never_larger_than_one_mebibyte` in crates/node/src/peer_blob/tests.rs
- AC-4: `ac4_a_key_outside_the_copied_prefixes_is_not_found_and_never_read` in crates/node/src/peer_blob/tests.rs
- AC-5: `ac5_an_answer_the_pool_cannot_hold_is_refused_and_the_reservation_returns`, `ac5_a_malformed_request_is_a_bad_request` in crates/node/src/peer_blob/tests.rs
- AC-6: `ac6_an_inconsistent_peer_fails_the_get_and_the_copy_leaves_nothing`, `ac6_a_peer_that_finds_bytes_past_the_end_is_a_protocol_error`, `a_missing_reply_is_unavailable_and_a_garbled_one_a_protocol_error` in crates/node/src/peer_blob/tests.rs
- AC-7: `ac7_writes_deletes_listings_and_registers_are_denied_without_a_call` in crates/node/src/peer_blob/tests.rs

Planted faults seen red before sign-off: a handler that serves keys outside the copied prefixes fails AC-4; a store that skips the length and byte-count checks fails AC-6.
