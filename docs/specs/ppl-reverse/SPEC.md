# PPL reverse and table

`| reverse` and `| table a, b` as the stock plugin answers them (stock 3.10.0 recorded in `fixtures/sql`).

## Acceptance criteria

- AC-1: `reverse` after a `sort` flips the direction of every sort key, so the search returns the rows in the reverse order; twice is the original; a `where` before it is kept.
- AC-2: `reverse` with no sort leaves the rows as they are (stock does the same).
- AC-3: `reverse` after a sort that a `head` already cut is 400: stock reverses the rows the head kept, which a flipped sort cannot give.
- AC-4: `table` takes the same arguments as `fields` and means the same.
