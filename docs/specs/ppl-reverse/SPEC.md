# PPL reverse and table

`| reverse` and `| table a, b` as the stock plugin answers them (stock 3.10.0 recorded in `fixtures/sql`).

## Acceptance criteria

- AC-1: `reverse` after a `sort` flips the direction of every sort key, so the search returns the rows in the reverse order; twice is the original; a `where` before it is kept.
- AC-2: `reverse` with no sort leaves the rows as they are (stock does the same).
- AC-3: `reverse` after a sort and a `head` turns around the rows the head kept, as stock does: the search is the head's own and the page comes back last first, twice is the head's order. A `head` or `sort` after it, and the pair beside stats, dedup, a window or a join, are 400s that name the limit.
- AC-4: `table` takes the same arguments as `fields` and means the same.
