# Verified: sql-join

- AC-1: `an_inner_join_keeps_matching_rows_and_names_columns_as_written` in crates/query/tests/it/sql_join.rs.
- AC-2: `a_left_join_keeps_unmatched_left_rows_with_nulls` in crates/query/tests/it/sql_join.rs.
- AC-3: `limit_and_offset_cut_the_joined_rows` in crates/query/tests/it/sql_join.rs.
- AC-4: `what_a_join_does_not_serve_is_refused_by_name` in crates/query/tests/it/sql_join.rs.
- AC-5: `a_join_is_two_searches_and_answers_in_the_jdbc_shape` in crates/node/tests/server/sql_join.rs.
- AC-6: `every_statement_gives_stock_rows_or_is_a_listed_refusal` in crates/query/tests/it/recorded.rs.
- AC-7: `a_join_reads_one_block_a_side_and_builds_no_more_rows_than_it_keeps` in crates/query/tests/it/sql_join.rs.
- AC-8: `tables_may_go_without_aliases_and_a_qualifier_matches_in_any_case` in crates/query/tests/it/sql_join.rs.
- AC-9: `where_conditions_go_to_the_search_of_their_side` in crates/query/tests/it/sql_join.rs.
- AC-10: `a_column_the_select_list_leaves_out_still_orders_the_rows_and_is_not_answered`, the recorded `join-order-unselected` case, `one_selected_column_orders_the_joined_rows` and `a_sort_needs_every_joined_row_within_one_block` in crates/query/tests/it/sql_join.rs.
