# Live queries: verification

Run in the cloud sandbox with `cargo test -p oss-node --features reader,writer,coordinator`.

- AC-1: `a_running_search_is_listed_with_its_body_and_gone_when_its_guard_drops` (node, `src/insights_live_tests.rs`) and `a_search_running_on_another_node_is_listed_while_it_runs` (node, `tests/insights_cluster.rs`: a writer and two search nodes, a search on one listed through the other with indices, opaque id, a running time and a phase, and gone once it ended). `a_search_that_panics_is_taken_out_of_the_table` (the guard drops on unwind; no test drives a failing handle end to end).
- AC-2: `the_longest_running_is_first_and_filters_apply_before_the_cut` and `a_large_table_cut_to_a_small_size_answers_that_size` (node, `src/insights_live_tests.rs`).
- AC-3: `past_the_table_cap_a_search_is_counted_not_tracked_and_zero_tracks_none` (node, `src/insights_live_tests.rs`).
- AC-4: `a_search_running_on_another_node_is_listed_while_it_runs` (three nodes counted in the nodes member, and local=true answers this node with no nodes member).
- AC-5: `running_searches_merge_by_running_time_and_group_by_the_key` (node, `src/insights_merge.rs`); no live answer is grouped end to end.
- AC-6: `tracking_cost` (ignored measurement, release build, sandbox, provisional): one begin and end 255 ns including one short string, under the 2 microsecond bound. Limitation: one thread, uncontended, with a trivial start closure; the tenant lookup and a contended lock are not measured.
- Store requests: none by construction (peers come from held leases); no test counts them.
