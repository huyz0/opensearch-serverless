# Verification

Live stock OpenSearch 3.10.0 with the Reactor transport emitted results before the upload ended for size and interval batches. The Rust suites used TCP sockets and the in-process object-store emulator.

- AC-1: `streaming_bulk_checks_all_four_methods_and_paths_without_applying_writes` checks the default refusal and authorization. `duplex_bulk_emits_a_counted_batch_before_the_upload_ends` exercises the enabled root path. `duplex_bulk_flushes_on_the_interval_without_the_next_request_chunk` exercises the enabled named path.
- AC-2: `duplex_bulk_emits_a_counted_batch_before_the_upload_ends` and `duplex_bulk_flushes_on_the_interval_without_the_next_request_chunk` read one JSON object per response chunk and check input order, the timed or counted boundary, and the final partial batch.
- AC-3: Both HTTP/1.1 tests withhold further upload until a result arrives. `an_http2_streaming_bulk_keeps_data_boundaries_with_a_declared_length` verifies the same behavior through the assembled HTTP/2 edge with a declared content length.
- AC-4: The socket tests apply real bulk writes through the local writer. `duplex_bulk_leaves_a_reply_incomplete_when_a_later_chunk_is_invalid` verifies that a later invalid piece sends no further mutations and does not finish the reply.
- AC-5: `duplex_bulk_rejects_an_oversized_first_batch_without_writing` verifies 429 before writes and releases the bulk grant. `bulk_transport_pieces_keep_their_boundaries_inside_a_fixed_buffer` and `a_bulk_batch_deadline_preserves_a_chunk_boundary_and_trailer_progress` verify bounded reads and resumable framing.
