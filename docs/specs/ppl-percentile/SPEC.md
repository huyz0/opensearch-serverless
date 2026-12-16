# PPL percentile

`stats percentile(field, p)` and `percentile_approx(field, p)` as the stock plugin answers them (stock 3.10.0 recorded in `fixtures/sql`): the percent as a number from 0 to 100, the column named with the call as written (`percentile(age, 50)`), the field's own type, a group with no values answering 0.

## Acceptance criteria

- AC-1: a percentile lowers to a `percentiles` aggregation of the one percent; the answer is read by the value of its key, so the engine's spelling of the key does not matter; a whole-number field answers whole numbers.
- AC-2: a group with no value answers 0 (`0.0` for a double).
- AC-3: a percent outside 0..=100, a missing or non-number percent, or a field that is not a number is a 400; SQL has no percentile function here.
