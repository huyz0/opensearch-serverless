# Stock shard wire, search phases: verified

2026-12-24, on the branch of its PR.

- AC-1: `every_recording_decodes_and_re_encodes_to_the_same_bytes` in crates/stock-wire/tests/search/main.rs passes over the 22 rows of crates/stock-wire/tests/fixtures/search.txt; `SearchWireRecordings.java` wrote them against the 3.10.0 jars and checked each read back by Java to the same bytes.
- AC-2: `a_can_match_request_built_here_is_the_recorded_bytes`, `fetch_requests_built_here_are_the_recorded_bytes`, `small_messages_built_here_are_the_recorded_bytes`, `a_sorted_query_result_built_here_is_the_recorded_bytes` and `fetch_results_built_here_are_the_recorded_bytes` in crates/stock-wire/tests/search/built.rs pass.
- AC-3: the two refused rows in the AC-1 test; `a_suggest_a_profile_or_dfs_statistics_are_refused_by_name` in crates/stock-wire/tests/search/fields.rs; the unit tests `unknown_kinds_are_refused_by_number` (search/sort.rs), `search_types_follow_stock_ids` (search/request.rs), `an_unknown_last_doc_flag_is_refused` (search/phase.rs), `an_unknown_explanation_value_is_refused` (search/hit_parts.rs), `indices_options_refuse_an_ordinal_past_the_enum` (search/context.rs) and `each_refusal_keeps_its_name` (search/source.rs) pass.
- AC-4: `no_prefix_or_byte_change_panics` (tests/search/main.rs), `nesting_and_counts_past_the_bytes_are_refused` (tests/search/fields.rs) and `nested_readers_hold_memory_in_proportion_to_the_input` (tests/search_alloc.rs) pass. The memory test was seen red with the reservation cap lifted: 536,822,784 bytes held for a 1 MiB message.
- AC-5: `scripts/tree-checks.sh` passes; `cargo clippy -p oss-stock-wire -p oss-transport --all-targets -- -D warnings` is clean; the largest search source file is 356 lines.
