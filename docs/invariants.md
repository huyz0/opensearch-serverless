# Invariants

The properties the system must never lose, each linked to the check or test that enforces it. `scripts/check-invariants.py` fails when a row names a test or script that does not exist, or names nothing. A row marked `NOT-YET:` is a stated gap, not a hidden one; it gets real evidence when the code it constrains exists. Rationale: [principles.md](principles.md).

| Id | Invariant | Evidence |
|---|---|---|
| I-1 | Every S3 call goes through `oss-blob`; no other crate depends on an S3 client | `scripts/check-s3-access.py` |
| I-2 | LIST is billed in the PUT class, and every LIST call site is justified | `list_is_priced_like_put`, `list_counts_toward_the_put_class`, `scripts/check-s3-access.py` |
| I-3 | Every S3 attempt, failed ones included, is counted by the meter as one attempt of its kind | `records_each_kind_separately`, `class_total_saturates`, `each_operation_records_exactly_one_attempt_of_its_kind`, `a_failed_attempt_is_still_one_attempt_and_one_error`, `no_free_buffer_is_busy_and_sends_nothing` |
| I-4 | An idle index makes zero periodic S3 requests | `an_idle_index_makes_no_requests`, `an_index_opens_once_with_two_gets_and_no_list` |
| I-5 | A write is acknowledged after exactly one PUT to its node's write log, whatever the number of shards it touches | `a_window_of_any_number_of_shards_is_one_put`, `the_next_write_to_a_shard_is_one_put_in_one_round` |
| I-6 | A segment is uploaded as one immutable blob and never rewritten | `a_new_segment_is_one_blob_and_one_swap_with_no_reads_after_the_first`, `a_taken_blob_name_gets_a_unique_one`, `a_new_file_of_a_published_segment_takes_a_fresh_blob_name_without_trying_the_plain_one` |
| I-7 | A fenced-out writer cannot overwrite its successor's log slot | `a_fenced_writer_lands_nothing_more`, `a_fence_from_a_stale_lease_is_searched_for_again_above_the_deleted_slots` |
| I-8 | Crate dependencies point downward; reader and writer are independent | `scripts/check-layering.py` |
| I-9 | `unsafe` appears only item by item, with a SAFETY comment, never module- or crate-wide; `unsafe impl Send/Sync`, `transmute` and FFI only with the owner's OK ([unsafe.md](unsafe.md)) | `scripts/check-unsafe.py` |
| I-10 | No Rust file over 1,000 lines; over 500 only on the shrinking baseline | `scripts/check-module-size.py` |
| I-11 | Tests never reach real AWS | `scripts/check-test-endpoints.py` |
| I-12 | Each role is compiled in only when its build switch is on | `roles_follow_the_build_switches` |
| I-13 | Every in-scope REST endpoint matches OpenSearch's recorded responses, or its difference is documented | `recorded_fixtures_replay_cleanly`, `the_reader_node_answers_every_search_fixture_as_opensearch_did`; differences in [compatibility.md](compatibility.md) |
| I-14 | Every Rust source file is traceable to the Java it ports, or marked new with a reason | `scripts/check-port-map.py` |
| I-15 | No request path reads a whole body or blob into memory, or uses an unbounded queue; every request-path allocation states its bound | `clippy.toml`, `scripts/check-alloc.py`, `a_16_mib_object_streams_through_one_pooled_buffer` |
| I-16 | A request that would exceed a memory pool is refused (429) or held back, never allowed to exhaust memory | `no_free_buffer_is_busy_and_sends_nothing`, `take_up_to_the_limit_then_refuse_one_more_byte`, `reserve_exactly_free_bytes_then_refuse_one_more`, `count_checkouts_succeed_and_one_more_is_refused`, `sixteen_threads_never_exceed_the_buffer_count_or_pool_limits` |
| I-17 | Peak memory under sustained load stays under the node's configured budget | `peak_heap_under_sustained_load_stays_within_the_budget`, `ten_thousand_checkouts_and_reservations_allocate_nothing` |
| I-18 | A reader opens a shard's published commit with two GETs (the descriptor and commit registers) and ranged GETs of the files it reads: no LIST, no HEAD, no write | `the_commit_is_found_with_two_gets_and_no_list`, `the_engine_opens_both_segments_with_ranged_reads_only` |
| I-19 | With writer merging on, a merge makes no blob request and takes no more memory than its reservation from the open-indexes pool, one merge at a time per node; with it off (`serverless.writer.merge.enabled` false) a shard's commits are what they were | `merging_costs_no_more_requests_than_not_merging`, `a_refused_gate_skips_the_merge_and_the_refresh_succeeds`, `without_merging_every_refresh_leaves_a_segment` |
| I-20 | A snapshot's embedded global state is read back exactly as written, is at most 4 MiB, and a restore only puts documents and merges settings: it deletes nothing | `what_is_written_is_read_back_and_an_empty_state_writes_nothing`, `a_state_of_exactly_the_limit_is_taken_and_one_byte_more_names_the_set`, `a_restore_puts_the_documents_back_and_merges_the_settings_without_deleting` |
| I-21 | A background call reaches only the routes its `Local` allows, and is refused as a request is before its handler runs | `a_route_off_the_allowlist_is_refused_before_its_handler_runs`, `a_local_call_is_refused_as_a_request_is` |
