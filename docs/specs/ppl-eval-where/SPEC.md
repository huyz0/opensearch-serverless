# PPL where over an eval column

`eval x = age + 1 | where x > 30` as the stock plugin answers it (stock 3.10.0 recorded in `fixtures/sql`): the comparison is made on the expression, so it is the same `script` query a comparison with arithmetic already is, with the literal as a `params` entry.

## Acceptance criteria

- AC-1: a comparison of an eval column in a `where`, alone or inside `and`, `or` and `not`, lowers to a script query on the column's expression; a comparison of a plain field beside it stays a plain query.
- AC-2: `in`, `between`, `isnull` and `like` over an eval column are a 400 naming the limit.
