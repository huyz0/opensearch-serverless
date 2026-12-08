# PPL where after stats

`stats ... | where <aggregate or alias> <op> <number>` as the stock plugin answers it (stock 3.10.0 recorded in `fixtures/sql`). It is the HAVING of the aggregation, so the buckets are cut where they are read and the search body is unchanged.

## Acceptance criteria

- AC-1: a `where` after `stats` that compares an alias, an aggregate call or the plugin's name for a bare count (`` `count()` ``) with a number keeps the buckets that pass; a later `sort` still applies.
- AC-2: a `where` after `stats` that is anything else (two comparisons, a group field, a second `where`, a null) is a 400 naming the limit.
- AC-3: a HAVING names its column by position, so a PPL alias or the rewritten `count()` name selects the same column the plan reads.
