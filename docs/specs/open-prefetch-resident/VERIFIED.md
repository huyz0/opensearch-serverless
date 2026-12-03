# Verified: open prefetch skips resident files

- AC-1: `a_reopen_over_a_warm_disk_tier_skips_the_files_it_holds_when_asked` in crates/reader/src/prefetch/tests.rs: a four-segment index reopened over a warm disk tier made 15 requests with the default and 2 with skip_resident on (emulator, provisional); both read 40 documents; `the_search_after_a_refresh_reads_only_the_new_segment_when_skipping` in crates/node/tests/server/push_read.rs: the search after a push that added one segment to a four-segment index made 6 requests with the default and 2 with skip_resident on (file store, provisional)
- AC-2: `a_reopen_over_a_warm_disk_tier_skips_the_files_it_holds_when_asked` in crates/reader/src/prefetch/tests.rs (the default arm, 15 requests as before); `a_cold_open_reads_its_files_in_one_round_after_the_two_registers` in the same file is unchanged and passes
- AC-3: `skipping_resident_files_is_on_and_follows_the_cluster_then_the_node` in crates/node/tests/it/open_prefetch.rs
- AC-4: NOT-RUN: this repo does not test it; lucene-rust PR 690 tests it (a_file_is_resident_when_the_disk_tier_holds_all_its_pages)

The reader test was seen failing before the reader change (15 against 15). The node test was written with its code and not seen red separately. The 15 to 2 figure is a reopen of the same commit; the push_read test measures the reopen after a real refresh (6 to 2, the descriptor and the new segment's one ranged read). NOT-RUN: `scripts/gate.sh`, coverage, mutants.
