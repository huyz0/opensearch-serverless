# Stock shard wire, bulk and get: verified

2026-12-24, on the branch of the bulk and get codec PR. Recordings: `crates/stock-wire/tests/fixtures/bulk-get.txt`, 52 rows written by `BulkGetRecordings.java` against the `org.opensearch:opensearch:3.10.0` jars.

- AC-1: `every_recording_decodes_and_re_encodes_to_the_same_bytes`, with the fields checked by `a_shard_bulk_carries_the_fields_java_wrote`, `the_primary_and_replica_phases_carry_their_terms_and_checkpoints`, `a_shard_response_carries_results_and_failures` and `gets_carry_the_fields_java_wrote` (crates/stock-wire/tests/bulk_get.rs).
- AC-2: `a_get_built_in_rust_writes_what_java_wrote`, `a_bulk_and_its_primary_phase_built_in_rust_write_what_java_wrote`, `a_missing_document_built_in_rust_writes_what_java_wrote`, and `a_read_exception_keeps_its_bytes` for an exception built in Rust.
- AC-3: `an_unknown_write_type_or_enum_constant_is_refused_by_number`, `an_unknown_script_type_is_refused`, `a_suppressed_exception_with_fields_of_its_own_stops_the_read` (crates/transport/tests/it/wire/exceptions.rs), `a_shard_bulk_with_no_shard_id_is_refused` (crates/stock-wire/tests/refusals.rs), `a_type_id_not_ported_is_refused_by_number` and `an_exception_with_unported_fields_or_none_is_refused`.
- AC-4: `no_prefix_or_byte_change_of_a_recording_panics` and `a_count_past_the_bytes_left_is_refused_before_allocating`.
- AC-5: `scripts/tree-checks.sh` passes; the largest source file is 445 lines.
- AC-6: `every_recording_decodes_and_re_encodes_to_the_same_bytes` over the 28 generic value rows and 10 format rows; `a_type_id_not_ported_is_refused_by_number` and `a_plugin_format_is_refused_by_name`.
- AC-7: `every_recorded_bulk_and_get_message_decodes_and_re_encodes` and `recorded_answers_agree_with_their_requests` (crates/stock-wire/tests/live_frames.rs), over the 4 `bulk[s]`, 5 `bulk[s][r]`, 1 `get[s]` and 1 `mget[shard][s]` exchanges of `fixtures/stock-3.10.0/three-nodes`. Swapping `ReplicaResponse`'s two checkpoints in both read and write fails the second test on the first replica answer.
