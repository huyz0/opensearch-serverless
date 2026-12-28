# Verified: ppl-span

- AC-1: `a_span_is_a_histogram_source_named_as_the_plugin_names_it` in crates/query/tests/it/ppl_span.rs, and the recorded `ppl-span-int`, `ppl-span-two`, `ppl-span-sort` cases replayed by `every_ppl_statement_gives_stock_rows_or_a_listed_refusal` in crates/query/tests/it/recorded_ppl.rs.
- AC-2: `a_span_that_is_not_a_plain_number_width_over_a_number_is_a_400` in crates/query/tests/it/ppl_span.rs; `ppl-span-float`, `ppl-span-text` and `ppl-span-zero` are in `LATER` of crates/query/tests/it/recorded_ppl.rs.
- AC-3: `a_span_of_a_date_is_a_date_histogram_read_back_as_a_timestamp` and `a_date_span_names_every_unit_and_a_far_away_key_is_null` in crates/query/tests/it/ppl_span.rs, and the recorded `ppl-span-date`, `ppl-span-month`, `ppl-span-days`, `ppl-span-hours`, `ppl-span-day`, `ppl-span-year-city` cases.
- AC-4: `a_named_span_names_its_column` in crates/query/tests/it/ppl_span.rs and the recorded `ppl-span-alias` case replayed by `every_ppl_statement_gives_stock_rows_or_a_listed_refusal` in crates/query/tests/it/recorded_ppl.rs.
