# PPL bin

`| bin <field> span=<n> [as <name>]` as the stock plugin answers it (stock 3.10.0 recorded in `fixtures/sql`): the field becomes the text of its bucket, `"30-40"` for 34 and a span of 10; a missing value stays null; negative values floor (`"-10-0"`); a double field floors too.

## Acceptance criteria

- AC-1: a numeric field with a whole-number span above zero answers `low-high` text, under the field's own name or the `as` name; the search reads only the field.
- AC-2: `bins=`, `start`, `end`, `minspan`, a missing or fractional span, a bin over a text or date field, and a span of zero are named 400s (stock buckets a date by time, answers null for text and for zero).
- AC-3: `stats` over or by a column made by `eval` or `bin` is a named 400, since the aggregation would read the stored field and answer different rows.

## Cost

Zero requests beyond the statement's one search; the label is made from the returned rows.
