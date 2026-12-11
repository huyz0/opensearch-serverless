# Query insights on one node: verification

Run in the cloud sandbox with `cargo test -p oss-node --features reader,writer,coordinator`.

- AC-1: `a_search_is_recorded_with_its_breakdown_and_filters_narrow_the_answer` (node, `tests/it/insights_route.rs`) and `a_cold_search_is_kept_with_its_store_reads_and_off_keeps_nothing` (node, `tests/search_time_split.rs`, a booted search node: source cold_open with store time and bytes).
- AC-2: `a_window_keeps_the_worst_n_of_each_metric_and_builds_no_other` (node, `src/insights_tests.rs`).
- AC-3: `a_window_past_its_time_is_closed_and_the_oldest_closed_one_dropped` (node, `src/insights_tests.rs`).
- AC-4: `a_tenants_worst_survive_slower_searches_of_others_and_filters_narrow` (node, `src/insights_tests.rs`) and the opaque id filter in `a_search_is_recorded_with_its_breakdown_and_filters_narrow_the_answer`.
- AC-5: `only_the_tracked_tenants_with_the_worst_searches_have_a_list` (node, `src/insights_tests.rs`).
- AC-6: `a_cold_search_is_kept_with_its_store_reads_and_off_keeps_nothing` (the setting at false) and `a_type_that_is_not_kept_is_refused_and_the_route_never_records_itself` (node, `tests/it/insights_route.rs`).
- AC-7: `recording_cost` (node, `src/insights_tests.rs`, ignored; `cargo test -p oss-node --release --features reader,writer,coordinator --lib insights::tests::recording_cost -- --ignored --nocapture`): 536 ns a search in a release build on the sandbox, the worst case for rejection (5,000 tenants over 1,000 tracked, a tenant name built each call). Provisional, one machine, not measured with the whole request around it.
- AC-7 (whole search): `insights_overhead` (node, `tests/search_time_split.rs`, ignored; `cargo test -p oss-node --release --features reader,writer,coordinator --test search_time_split insights_overhead -- --ignored --nocapture`): one client over TCP, warm 300-document index, 3,000 searches each, off 251 and 257 microseconds, on 305 and 245; the runs differ by more than the setting does, so no cost of recording can be read from it. Provisional, sandbox.
- AC-8: `an_insights_route_is_all_access` (node, `src/security_authz/tests.rs`).
- AC-9: `a_window_older_than_the_settings_keep_is_not_served_and_a_zero_is_never_kept`, `a_tenant_limit_lowered_since_is_met_by_the_next_insert` and `a_body_is_noted_up_to_its_cap_by_characters_and_ends_with_its_guard` (node, `src/insights_tests.rs`).
