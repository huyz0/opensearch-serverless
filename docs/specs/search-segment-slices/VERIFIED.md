# Verified

Emulator, 4 cores, release build, so every timing is provisional. Numbers from `crates/reader/tests/segment_slices.rs` (ignored runs `timings` and `under_load`, `SLICE_DOCS=1500000`: 1.5M documents in 150 segments).

- AC-1: the existing reader and node search tests at the default; `a_search_takes_the_idle_cores_and_no_more` (setting 1 gives one slice).
- AC-2: `slices_return_the_hits_and_totals_of_one_collector` (every search forced to split after four segments), `reduce_keeps_the_best_window_and_sums_the_counts`, `reduce_reports_a_lower_bound_when_a_slice_stopped_counting` in crates/reader/src/search_slices_tests.rs; lucene-rust's index_searcher_fixtures test for the search itself against Java-recorded hits.
- AC-3: `the_cluster_setting_reaches_the_reader_at_each_search` in crates/node/tests/it/segment_slices_setting.rs (seen red with the push to the reader removed).
- AC-4: `a_search_takes_the_idle_cores_and_no_more`.
- AC-5: `cargo test -p oss-reader --release --test segment_slices -- --ignored --nocapture` (the timings and under_load runs). Idle (setting 4 against 1, p50, final design): match_all 42 vs 45 us; match word w3 256 vs 258 us (0.26 vs 0.27 ms on a second query); size-1000 two-word match 1.36 vs 1.35 ms; bool with a filter 1.26 vs 1.24 ms; range filter 89 vs 91 us; no-match term 40 vs 42 us (so up to about 7% on the smallest queries, 3 to 5% at 0.26 ms); four-word counted match 2.90 vs 1.91 ms (1.5x); bool with range counted, size 100, 3.10 vs 2.31 ms (1.3x). An earlier run of the same code gave 1.7x and 1.6x; the spread between runs is that large.
  Under load (searches a second, 1 / 2 / 4 / 8 clients, setting 1 against 4): four-word counted match 344/624/1107/1143 against 518/761/1267/1058; bool counted 275/514/948/903 against 542/735/971/1042; `match w3` 3526/5822/11564/11139 against 3045/5900/10783/10593 (the one-client cheap-query loss is 14% in this run and 8% on p50; the other runs of it were within 5%). At 8 clients p90 is 11.0 vs 11.3 ms and 14.2 vs 11.5 ms for the two counted queries, inside the run-to-run spread.
- AC-6: `slices_return_the_hits_and_totals_of_one_collector` asserts `splits()` rose with escalation forced and did not with it set out of reach.

Earlier designs measured and dropped: slicing from the start (a 6 us query became 63 us; a 1.4 ms query was break-even), and splitting after 0.5 ms with no estimate of what is left (a 1.4 ms size-1000 query 27% slower).

Constants (0.5 ms, 1.5 ms, four segments between looks at the clock) come from this one 4-core box and one synthetic corpus; the projection from documents covered assumes cost is spread evenly over documents, which a skewed segment mix breaks either way. Not measured: peak memory and thread count of a split search; a machine with more than 4 cores; a store with request latency (each slice's reads overlap, so a cold search should gain more). Not run locally: gate.sh, coverage, mutation sweep.
