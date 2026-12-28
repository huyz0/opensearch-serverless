# Verified: sql-filter

- AC-1: `a_filter_with_no_where_is_the_whole_query`, `a_filter_beside_a_where_keeps_both` and `a_window_reads_rows_so_it_takes_the_filter` in crates/query/tests/it/sql_filter.rs.
- AC-2: `an_aggregate_is_left_as_the_plugin_leaves_it` in crates/query/tests/it/sql_filter.rs.
- AC-3: `a_filter_that_is_not_an_object_is_refused` in crates/query/tests/it/sql_filter.rs and `an_unreadable_filter_is_refused_and_null_forms_run` in crates/node/tests/server/sql_cursor.rs.
- AC-4: `a_filter_is_part_of_the_search_of_a_statement_that_reads_rows` in crates/node/tests/server/sql_parameters.rs.
