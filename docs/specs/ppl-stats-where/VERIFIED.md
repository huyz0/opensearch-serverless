# Verified: ppl-stats-where

- AC-1: `where_after_stats_keeps_the_buckets_that_pass` in crates/query/tests/it/ppl_reverse.rs, and the recorded `ppl-stats-where-alias`, `ppl-stats-where-count`, `ppl-stats-where-call`, `ppl-stats-where-sort` cases replayed by `every_ppl_statement_gives_stock_rows_or_a_listed_refusal` in crates/query/tests/it/recorded_ppl.rs.
- AC-2: `where_after_stats_refuses_what_it_cannot_compare` in crates/query/tests/it/ppl_reverse.rs (the refusal names the limit).
- AC-4: `where_after_stats_joins_aggregate_and_group_conditions_with_and` in crates/query/tests/it/ppl_reverse.rs, and the recorded `ppl-stats-where-and`, `ppl-stats-where-two` cases.
- AC-5: `where_after_stats_joins_aggregate_and_group_conditions_with_and` (the query holds the group test, including a negation) and the recorded `ppl-stats-where-group`, `ppl-stats-where-gand`, `ppl-stats-where-gnot` cases.
- AC-3: `having_keeps_the_buckets_that_pass_and_takes_an_alias` in crates/query/tests/it/aggregates.rs, and the recorded `ppl-stats-where-count` case.
- AC-6: `a_group_row_stays_when_any_of_the_or_terms_holds`, `an_or_group_and_an_and_chain_in_two_wheres_both_apply`, `and_binds_tighter_than_or`, `an_or_that_spreads_into_too_many_groups_is_refused`, `string_comparisons_order_the_keys` and `what_or_cannot_hold_is_refused_by_name` in crates/query/tests/it/ppl_having_or.rs, and the recorded `ppl-stats-where-or`, `ppl-stats-where-or-agg`, `ppl-stats-where-or-none`, `ppl-stats-where-or-mixed`, `ppl-stats-where-or-and2`, `ppl-stats-where-and-or`, `ppl-stats-where-or-and3` cases.
