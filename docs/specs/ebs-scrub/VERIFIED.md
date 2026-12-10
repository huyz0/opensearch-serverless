# Verified: checksum scrub

Tests in crates/node/src/local_copy/tests/scrub.rs and scrub_repair.rs; each was seen red under a planted fault.

- AC-1: MET. `a_walk_reads_each_pinned_file_once_and_no_reader_only_run` (red when a run nobody pins is read or counted, and with files read at their blob offset rather than their offset in the run) and `a_run_that_cuts_a_pinned_file_checks_only_the_files_inside_it` (red without the wholly-inside check).
- AC-2: MET. `a_flipped_byte_in_a_pinned_file_is_found_at_its_own_offset` in crates/node/src/local_copy/tests/scrub.rs finds and counts it; `a_bad_file_is_copied_alone_and_its_good_neighbour_split_out_with_no_get` in crates/node/src/local_copy/tests/scrub_repair.rs copies it from the object store, counts it repaired, and a confirmation of the unchanged pins counts the node with no GET.
- AC-3: MET. `a_bad_file_is_copied_alone_and_its_good_neighbour_split_out_with_no_get` (a good file two shards pin split out with no GET, only the bad file fetched, the old run released and deleted, both shards' confirmations count the node, the next walk clean; red with no split, and with the swap before the copy) and `a_second_bad_file_is_copied_alone_and_a_stale_split_file_replaced` (red when a bad split file is not copied alone, and when a split file left behind is trusted).
- AC-4: MET. `a_failed_repair_still_removes_the_bad_run_and_retries_on_a_backoff` (the run removed, the bad file missing and not counted by a confirmation, the waiting gauge 1, the shard still named held, no try before the backoff, the wait doubling and capped, copied after the outage; red with no retry entry, with retries ignoring the backoff, and with no cap).
- AC-5: PARTLY MET. `a_walk_reads_each_pinned_file_once_and_no_reader_only_run` (each file charged to the pace, nothing read with nothing held). NOT-RUN: the rate setting and its thread (SC-iii).
- AC-6: PARTLY MET. `the_swap_waits_for_every_good_file_to_be_held_alone` (red with the check removed) and `a_file_good_again_under_the_claim_is_a_race_and_nothing_moves` (red with no re-read under the claim). NOT-RUN: a confirmation racing the swap on a barrier; the lock order (claim, then named) is by reading.
- AC-7: PARTLY MET. `a_run_let_go_while_read_is_skipped_not_counted_bad` in crates/node/src/local_copy/tests/scrub.rs (red with the index re-check removed). NOT-RUN: a split file whose shard let go meanwhile (`settle` is called; no test).
- AC-8: PARTLY MET. `a_short_or_absent_file_is_missing_and_a_failed_read_is_a_read_error` (red with short reads not counted missing, and with read errors counted missing). NOT-RUN: copying the missing file again (SC-ii).
- AC-9: PARTLY MET. `a_walk_over_the_index_resumes_after_any_extent_in_key_then_offset_order` in crates/blob/src/copy/extent_tests.rs (red when the walk skips the rest of the cursor's key). NOT-RUN: the cursor file (SC-iii).
- AC-10: MET. `a_split_the_bound_refuses_falls_back_to_copying_every_pinned_file` (two GETs, no split, the run removed; red when the run is kept after a refused split).
- AC-11: PARTLY MET. `a_walk_reads_each_pinned_file_once_and_no_reader_only_run` makes no object-store request over good runs. NOT-RUN: the budget rows (SC-iii).
- AC-12: PARTLY MET. `a_walk_reads_each_pinned_file_once_and_no_reader_only_run` checks the counters and their JSON. NOT-RUN: in node stats (SC-iii).
- AC-13: NOT-RUN: SC-iii.
