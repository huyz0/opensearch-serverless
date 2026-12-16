# PPL where after stats

`stats ... | where <aggregate or alias> <op> <number> [and ...]` as the stock plugin answers it (stock 3.10.0 recorded in `fixtures/sql`). It is the HAVING of the aggregation, so the buckets are cut where they are read and the search body is unchanged.

## Acceptance criteria

- AC-1: a `where` after `stats` that compares an alias, an aggregate call or the plugin's name for a bare count (`` `count()` ``) with a number keeps the buckets that pass; a later `sort` still applies.
- AC-2: a `where` after `stats` that is anything else (a null, a test of a field that is neither an aggregate nor a group field) is a 400 naming the limit.
- AC-4: comparisons joined by `and`, in one `where` or in several, must all hold: two comparisons of aggregates cut the buckets together.
- AC-5: a test of a field the rows are grouped by, written in the same chain, filters the rows before they are grouped (the search's query holds it), which keeps the same groups whole as stock does.
- AC-3: a HAVING names its column by position, so a PPL alias or the rewritten `count()` name selects the same column the plan reads.
- AC-6: comparisons in one `where` after `stats` joined by `or` and `and`, `and` binding tighter, each of an aggregate or a group field, keep a group row when the whole holds; a group-field test is a test of the row here, not a filter of the search. The clauses are spread into at most 16 groups that must all hold (any comparison of a group may), over all wheres of the statement; a null and a longer expression are 400s that name the limit.
