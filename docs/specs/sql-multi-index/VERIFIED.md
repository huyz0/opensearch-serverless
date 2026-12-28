# Verified

- AC-1: `several_tables_are_read_in_order` in `crates/query/tests/it/sql_multi.rs`; the stock row is replayed (parsed, not compared) by `every_statement_gives_stock_rows_or_is_a_listed_refusal` in `crates/query/tests/it/recorded.rs`.
- AC-2: `several_tables_are_one_search_and_a_merged_mapping_first_type_wins` in `crates/node/tests/server/sql_multi_index.rs`.
- AC-3: `an_alias_beside_several_tables_is_refused`, `a_join_after_several_tables_is_refused` in `crates/query/tests/it/sql_multi.rs`.
- AC-4: `the_table_count_is_bounded` in `crates/query/tests/it/sql_multi.rs`.
