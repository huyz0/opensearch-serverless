# PPL stats by span

`stats ... by span(field, n)` as the stock plugin answers it (stock 3.10.0 recorded in `fixtures/sql`): a number cut into buckets `n` wide, named `span(field,n)`, the bucket's lower bound as its value, a missing value its own first bucket.

## Acceptance criteria

- AC-1: `by span(f, n)` over a numeric field lowers to a composite `histogram` source with `missing_bucket`, beside any other group fields, and the answer's bucket keys read back as whole numbers for an integer field.
- AC-2: a span of a time unit, a fractional or zero width, a field that is not a number, or an unknown field is a 400 naming the limit; a named span (`as b`) is not served yet.
