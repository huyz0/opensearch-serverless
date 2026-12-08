# SQL request parameters

`{"query": "... ?", "parameters": [{"type", "value"}]}` binds each `?` in order, as the stock SQL plugin does (stock 3.10.0 recorded).

## Acceptance criteria

- AC-1: a `?` takes the next entry as the literal it stands for (a string is data, never statement text); entry types `byte`, `short`, `integer`, `long` (a number or numeric text), `float`, `double`, `string`, `boolean`; the type name is case-insensitive.
- AC-2: more placeholders than entries is 500 `IllegalStateException` "Placeholder count is greater than parameter number N . Cannot convert PreparedStatement to sql query"; extra entries are ignored; a `?` with no `parameters` stays a syntax error.
- AC-3: another type is 400 "Unsupported parameter type X"; an entry without type or value, a value not of its type, or `parameters` that is not an array is 400 "Failed to parse request payload"; a refusal runs no search. PPL refuses `parameters` (400).
- AC-4: a page cursor carries the parameters of its statement, so the next page binds the same values.
- AC-5: bound values count against the statement's token bound.

Left: the `filter` body key (a separate slice), `timestamp`/`date` parameter types (stock refuses them too).
