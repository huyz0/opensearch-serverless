# Verified: ppl-percentile

- AC-1: `a_percentile_lowers_to_one_keyed_percent_and_reads_it_back_by_value` in crates/query/tests/it/ppl_percentile.rs, and the recorded `ppl-pct-two`, `ppl-pct-double`, `ppl-pct-by`, `ppl-pct-fraction`, `ppl-pct-edges` cases replayed by `every_ppl_statement_gives_stock_rows_or_a_listed_refusal` in crates/query/tests/it/recorded_ppl.rs.
- AC-2: `an_empty_double_percentile_is_a_double_zero` and the recorded `ppl-pct-by` case.
- AC-3: `a_percentile_that_is_out_of_range_or_not_a_number_field_is_a_400` in crates/query/tests/it/ppl_percentile.rs; `ppl-pct-over` and `ppl-pct-text` (stock answers other errors) are in `LATER` of crates/query/tests/it/recorded_ppl.rs.
