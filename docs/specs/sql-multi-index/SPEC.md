# SQL FROM with several tables

`SELECT … FROM a, b` reads several indices as one, as the stock plugin does.

## Acceptance criteria

- AC-1: `FROM a, b[, …]` parses to the names in order, at most 16.
- AC-2: one search over all names and one mapping read per name; a field in several indices takes the first index's type.
- AC-3: a table alias beside several tables, and a `JOIN` after several tables, are refused 400 (stock treats them as a join).
- AC-4: more than 16 names is refused 400 (use an alias); a missing index is the usual 404.

Not copied: stock types `count(*)` over several indices as a double.
