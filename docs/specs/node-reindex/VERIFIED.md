# Reindex between two indexes, with an optional Painless script: verified

Run 2026-11-27 in a Linux cloud sandbox (emulator store, so numbers are provisional). Coverage and mutants were not run in the sandbox.

- AC-1: `matching_documents_are_copied_to_the_destination` in crates/node/tests/server/reindex_route.rs
- AC-2: `a_script_edits_skips_or_deletes_in_the_destination` in crates/node/tests/server/reindex_route.rs
- AC-3: `op_type_create_conflicts_on_an_existing_document_and_index_overwrites` in crates/node/tests/server/reindex_route.rs
- AC-4: `reindex_max_docs_bounds_the_copy` in crates/node/tests/server/reindex_route.rs
- AC-5: `a_reindex_this_node_cannot_serve_is_refused` in crates/node/tests/server/reindex_route.rs
- AC-6: `hits_are_written_in_bulks_not_one_at_a_time` in crates/node/tests/server/reindex_route.rs, seen failing with the bulk size forced to one hit. Measured by hand (provisional: 4-core sandbox, emulator with the Java latency profile, one node, one shard, `cargo test --release -p oss-node --all-features --test reindex_measure -- --ignored --nocapture`): 100 docs with one hit a bulk: 15.6 s = 6 docs/s, 123 PUTs; with 500: 1.2 s = 80 docs/s, 8 PUTs; 3,000 docs with 500: 1.5 s = about 2,000 docs/s, 11 PUTs (one at a time did not finish in the client's 60 s).
- AC-7: `items_the_node_refuses_with_a_429_are_retried_and_counted` and `with_no_retries_a_refusal_fails_the_reindex_with_its_429` in crates/node/tests/server/reindex_route.rs, the first seen failing with the retry loop disabled. The walk's page path: `a_change_that_takes_pages_is_given_each_page_whole_and_its_answers_are_counted` and `a_page_answer_that_conflicts_aborts_the_walk_at_that_hit_when_asked_to` in crates/coordinator/tests/it/by_query.rs, seen failing first.
- AC-8: `skipped_and_written_hits_stay_matched_across_bulk_boundaries` in crates/node/tests/server/reindex_route.rs, seen failing with a skipped hit answered as written. AC-1 to AC-3 run at 1 and at 500 in the same file.
- AC-9: `slices_copy_source_shards_at_once_and_count_them_all`, `one_slice_and_a_bounded_max_docs_walk_one_shard_at_a_time`, `auto_slices_follow_the_shards_and_the_cap_refuses_more` and `a_conflict_in_one_slice_aborts_the_reindex` in crates/node/tests/server/reindex_slices.rs; the first and third seen failing with the worker count forced to one. The walk's sum: `walks_of_other_shards_add_up_and_keep_the_first_abort` in crates/coordinator/tests/it/by_query.rs. Not measured: the speedup over one walk (the rig's search half is fake).
- AC-7 (cancel): `a_cancel_ends_a_reindex_waiting_to_retry_a_refused_bulk` in crates/node/tests/server/reindex_cancel.rs, seen failing (the cancel waited out the 60 s backoff) with the cancel check removed from the backoff.
