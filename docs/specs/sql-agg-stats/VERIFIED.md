# Verified: sql-agg-stats

- AC-1: `distinct_counts_and_variances_lower_and_read_their_member` and `a_distinct_count_names_its_column_as_written_and_a_text_field_uses_its_keyword` in crates/query/tests/it/aggregates.rs, and the recorded `agg-distinct*`, `ppl-dc*`, `ppl-distinct-count-text` cases replayed by `every_statement_gives_stock_rows_or_is_a_listed_refusal` in crates/query/tests/it/recorded.rs.
- AC-2: `distinct_counts_and_variances_lower_and_read_their_member` in crates/query/tests/it/aggregates.rs, and the recorded `agg-var*`, `ppl-stddev-by` cases in crates/query/tests/it/recorded.rs.
- AC-3: the recorded `agg-distinct-group`, `agg-var-group`, `ppl-dc-by` and `ppl-stddev-by` cases, replayed by `every_statement_gives_stock_rows_or_is_a_listed_refusal` in crates/query/tests/it/recorded.rs.
- AC-4: `what_the_slice_does_not_serve_is_a_400` in crates/query/tests/it/aggregates.rs; `agg-distinct-two` is in `LATER` of crates/query/tests/it/recorded.rs.
