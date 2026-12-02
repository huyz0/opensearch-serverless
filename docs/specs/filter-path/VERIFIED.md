# `filter_path`: verified

Run on 2026-12-02 in a Linux sandbox: `cargo test -p oss-rest` and `cargo test -p oss-node --features writer --test nodes_routes`.

- AC-1: `a_named_path_keeps_its_value_whole_and_drops_the_rest`.
- AC-2: `arrays_are_looked_through_and_strings_keep_their_escapes`.
- AC-3: `globs_and_double_stars_match_as_stock_matches_them`.
- AC-4: `nothing_kept_is_an_empty_object_or_array`.
- AC-5: every filter test runs at chunk sizes 1 to 7 and whole; `long_strings_stream_in_pieces_kept_or_skipped`.
- AC-6: `a_list_past_its_bounds_is_refused_and_an_empty_one_is_no_filter`, `a_body_that_is_not_json_is_an_error`.
- AC-7: `filter_path_keeps_the_named_keys_on_any_route_and_leaves_errors_whole`.
- AC-8: `an_exclusion_drops_what_it_names_and_wins_over_an_include`, and the exclusion in `filter_path_keeps_the_named_keys_on_any_route_and_leaves_errors_whole`.
- AC-9: `source_false_leaves_the_source_out_and_lists_filter_it` (`cargo test -p oss-node --features reader,writer,coordinator --test server get_route`) and `source_includes_and_excludes_filter_a_stored_document`.
- AC-10: `a_glob_of_many_stars_over_a_long_name_matches_in_linear_steps` in crates/rest/src/filter_path/tests.rs (hung past 120 s before the matcher was made iterative)
