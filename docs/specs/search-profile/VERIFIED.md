# `profile: true`: verification

Run in the cloud sandbox with `cargo test -p oss-node --features reader,writer,coordinator`.

- AC-1: `profile_true_is_refused_where_nothing_writes_it_and_false_is_the_default` (reader, `src/dsl/source_tests.rs`).
- AC-2: `a_profiled_search_says_where_its_time_went` (node, `tests/search_time_split.rs`) and `a_body_gets_the_profile_as_its_last_member` (node, `src/search_profile.rs`).
- AC-3: `a_profiled_search_says_where_its_time_went` (node, `tests/search_time_split.rs`).
- AC-4: `a_profiled_search_says_where_its_time_went` (node, `tests/search_time_split.rs`).
- AC-5: `a_profile_in_an_item_is_refused_and_a_profiled_search_names_where_its_time_went` (node, `tests/it/msearch.rs`) and `a_route_that_writes_no_profile_refuses_one` (node, `tests/it/search_profile_paths.rs`).
- AC-6: `a_profiled_search_of_a_view_answers_a_profile_after_its_pit_id` (node, `tests/it/frozen_search.rs`) and `a_search_over_several_indices_and_an_aggregation_answer_a_profile` (node, `tests/it/search_profile_paths.rs`).
