# Verified: sql-window

- AC-1: `rank_functions_count_places_and_ties_within_a_partition` in crates/query/tests/it/sql_window.rs.
- AC-2: `aggregates_over_a_partition_or_the_whole_page` in crates/query/tests/it/sql_window.rs.
- AC-3: `the_search_is_sorted_by_the_partition_then_the_order_and_names_follow_the_text` and `windows_with_and_without_an_order_share_one_sort` in crates/query/tests/it/sql_window.rs.
- AC-4: `what_a_window_does_not_serve_is_refused_by_name` in crates/query/tests/it/sql_window.rs.
- AC-5: `a_result_past_the_cap_is_refused_and_a_table_alias_is_dropped` in crates/query/tests/it/sql_window.rs.
- AC-6: `a_window_is_one_sorted_search_and_answers_in_the_jdbc_shape` in crates/node/tests/server/sql_window.rs.
- AC-7: `every_statement_gives_stock_rows_or_is_a_listed_refusal` in crates/query/tests/it/recorded.rs.
- AC-8: `an_aggregate_with_an_order_runs_over_the_rows_so_far_and_the_ties_of_this_one` and `a_running_window_sorts_the_search_like_a_ranking_one` in crates/query/tests/it/sql_window.rs, and the recorded `window-running*` cases.
