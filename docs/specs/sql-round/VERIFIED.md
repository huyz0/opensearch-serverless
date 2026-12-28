# Verified: sql-round

- AC-1: `a_double_rounds_half_away_from_zero_to_the_digits` in crates/query/tests/it/expr_round.rs, and the recorded `ppl-round-double`, `ppl-round-digits`, `ppl-round-negative`, `sql-round` cases replayed in crates/query/tests/it/recorded.rs and recorded_ppl.rs.
- AC-2: `a_whole_number_keeps_its_type_and_rounds_only_to_tens` in crates/query/tests/it/expr_round.rs, and the recorded `ppl-round-int`, `ppl-round-int-negative`, `ppl-round-int-digits` cases.
- AC-3: `a_text_value_or_a_bad_digit_count_is_null_and_the_call_checks_its_arity` in crates/query/tests/it/expr_round.rs.
