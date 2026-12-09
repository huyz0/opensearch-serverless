# Verified: ppl-stats-where

- AC-1: `where_after_stats_keeps_the_buckets_that_pass` in crates/query/tests/ppl_reverse.rs, and the recorded `ppl-stats-where-alias`, `ppl-stats-where-count`, `ppl-stats-where-call`, `ppl-stats-where-sort` cases replayed by `every_ppl_statement_gives_stock_rows_or_a_listed_refusal` in crates/query/tests/recorded_ppl.rs.
- AC-2: `where_after_stats_refuses_what_it_cannot_compare` in crates/query/tests/ppl_reverse.rs (the refusal names the limit).
- AC-4: `where_after_stats_joins_aggregate_and_group_conditions_with_and` in crates/query/tests/ppl_reverse.rs, and the recorded `ppl-stats-where-and`, `ppl-stats-where-two` cases.
- AC-5: `where_after_stats_joins_aggregate_and_group_conditions_with_and` (the query holds the group test, including a negation) and the recorded `ppl-stats-where-group`, `ppl-stats-where-gand`, `ppl-stats-where-gnot` cases.
- AC-3: `having_keeps_the_buckets_that_pass_and_takes_an_alias` in crates/query/tests/aggregates.rs, and the recorded `ppl-stats-where-count` case.
