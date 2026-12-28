# Verified: ppl-reverse

- AC-1: `reverse_flips_every_key_of_the_sort` in crates/query/tests/it/ppl_reverse.rs, and the recorded `ppl-reverse-sort*`, `ppl-reverse-twice`, `ppl-reverse-where` cases replayed by `every_ppl_statement_gives_stock_rows_or_a_listed_refusal` in crates/query/tests/it/recorded_ppl.rs.
- AC-2: `reverse_is_nothing_without_a_sort_and_follows_a_where` in crates/query/tests/it/ppl_reverse.rs, and the recorded `ppl-reverse-plain`, `ppl-reverse-stats` cases.
- AC-3: `reverse_after_a_head_turns_around_the_rows_the_head_kept` and `reverse_of_a_head_refuses_what_follows_it_by_name` in crates/query/tests/it/ppl_reverse.rs, and the recorded `ppl-reverse-after-head` case.
- AC-4: `table_is_fields` in crates/query/tests/it/ppl_reverse.rs and the recorded `ppl-table` case.
