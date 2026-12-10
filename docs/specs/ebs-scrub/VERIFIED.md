# Verified: checksum scrub

Tests in crates/node/src/local_copy/tests/scrub.rs; each was seen red under a planted fault.

- AC-1: MET. `a_walk_reads_each_pinned_file_once_and_no_reader_only_run` (red when a run nobody pins is read or counted, and with files read at their blob offset rather than their offset in the run) and `a_run_that_cuts_a_pinned_file_checks_only_the_files_inside_it` (red without the wholly-inside check).
- AC-2: PARTLY MET. `a_flipped_byte_in_a_pinned_file_is_found_at_its_own_offset` finds and counts the bad file. NOT-RUN: the repair (SC-ii).
- AC-3: NOT-RUN: SC-ii.
- AC-4: NOT-RUN: SC-ii.
- AC-5: PARTLY MET. `a_walk_reads_each_pinned_file_once_and_no_reader_only_run` (each file charged to the pace, nothing read with nothing held). NOT-RUN: the rate setting and its thread (SC-iii).
- AC-6: NOT-RUN: SC-ii.
- AC-7: PARTLY MET. `a_run_let_go_while_read_is_skipped_not_counted_bad` (red with the index re-check removed). NOT-RUN: split files freed meanwhile (SC-ii).
- AC-8: PARTLY MET. `a_short_or_absent_file_is_missing_and_a_failed_read_is_a_read_error` (red with short reads not counted missing, and with read errors counted missing). NOT-RUN: copying the missing file again (SC-ii).
- AC-9: PARTLY MET. `a_walk_over_the_index_resumes_after_any_extent_in_key_then_offset_order` in crates/blob/src/copy/extent_tests.rs (red when the walk skips the rest of the cursor's key). NOT-RUN: the cursor file (SC-iii).
- AC-10: NOT-RUN: SC-ii.
- AC-11: PARTLY MET. `a_walk_reads_each_pinned_file_once_and_no_reader_only_run` makes no object-store request over good runs. NOT-RUN: the budget rows (SC-iii).
- AC-12: PARTLY MET. `a_walk_reads_each_pinned_file_once_and_no_reader_only_run` checks the counters and their JSON. NOT-RUN: in node stats (SC-iii).
- AC-13: NOT-RUN: SC-iii.
