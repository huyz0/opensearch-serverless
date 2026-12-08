# Verified: ppl-stats-where

- AC-1: `where_after_stats_keeps_the_buckets_that_pass` in crates/query/tests/ppl_reverse.rs, and the recorded `ppl-stats-where-alias`, `ppl-stats-where-count`, `ppl-stats-where-call`, `ppl-stats-where-sort` cases replayed by `every_ppl_statement_gives_stock_rows_or_a_listed_refusal` in crates/query/tests/recorded_ppl.rs.
- AC-2: `where_after_stats_is_one_comparison_of_an_aggregate` in crates/query/tests/ppl_reverse.rs; `ppl-stats-where-and` and `ppl-stats-where-group` are in `LATER` of crates/query/tests/recorded_ppl.rs.
- AC-3: `having_keeps_the_buckets_that_pass_and_takes_an_alias` in crates/query/tests/aggregates.rs, and the recorded `ppl-stats-where-count` case.
