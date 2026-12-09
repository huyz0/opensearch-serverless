# PPL stats by span

`stats ... by span(field, n)` as the stock plugin answers it (stock 3.10.0 recorded in `fixtures/sql`): a number cut into buckets `n` wide, named `span(field,n)`, the bucket's lower bound as its value, a missing value its own first bucket.

## Acceptance criteria

- AC-1: `by span(f, n)` over a numeric field lowers to a composite `histogram` source with `missing_bucket`, beside any other group fields, and the answer's bucket keys read back as whole numbers for an integer field.
- AC-2: a span of a fractional or zero width, a field that is not a number, or an unknown field is a 400 naming the limit; a named span (`as b`) is not served yet.
- AC-3: `by span(f, n<unit>)` over a date field with `s`, `m`, `h` or `d` lowers to a composite `date_histogram` with a fixed interval, and with one `M` or `y` to a calendar interval, `missing_bucket` set; the bucket keys read back as `yyyy-MM-dd HH:mm:ss`. A unit on a number, no unit on a date, a count of months or years, and weeks and quarters are a 400.
