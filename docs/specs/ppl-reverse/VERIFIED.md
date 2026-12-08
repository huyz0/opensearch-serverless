# Verified: ppl-reverse

- AC-1: `reverse_flips_every_key_of_the_sort` in crates/query/tests/ppl_reverse.rs, and the recorded `ppl-reverse-sort*`, `ppl-reverse-twice`, `ppl-reverse-where` cases replayed by `every_ppl_statement_gives_stock_rows_or_a_listed_refusal` in crates/query/tests/recorded_ppl.rs.
- AC-2: `reverse_is_nothing_without_a_sort_and_follows_a_where` in crates/query/tests/ppl_reverse.rs, and the recorded `ppl-reverse-plain`, `ppl-reverse-stats` cases.
- AC-3: `reverse_after_a_head_that_followed_a_sort_is_refused` in crates/query/tests/ppl_reverse.rs; `ppl-reverse-after-head` is in `LATER` of crates/query/tests/recorded_ppl.rs.
- AC-4: `table_is_fields` in crates/query/tests/ppl_reverse.rs and the recorded `ppl-table` case.
