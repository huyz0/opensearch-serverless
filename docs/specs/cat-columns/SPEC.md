# The cat tables take `h` and `s`, and `_cat/indices` leads with stock's columns

## Serves

The stock compatibility sweep (2026-12-02): Dashboards, opensearch-py's `cat` client and scripts ask `_cat/indices?h=index,health&s=index` and `_cat/health?h=status`. Every cat table answered `h` and `s` with 501, and `_cat/indices` had no `health` column and put `index` first where stock puts `health status`.

## Change

- `oss-coordinator`'s `Table` gains column aliases and `shape(h, s)`, as `RestTable` does: `h` names columns by header, alias or `*` glob, in the order given, each once, drops a name no column has, and heads a column chosen by alias with that alias; `s` orders rows by columns named or aliased, `:asc` or `:desc`, numbers as numbers and `null` first, ties keeping their order.
- `_cat/indices`, `_cat/health` and `_cat/nodes` take `h` and `s` with stock's aliases for their columns. `_list/indices` takes `h` and still refuses `s` with 501: a walk is ordered by name across pages, and sorting one page would look like sorting the walk.
- `_cat/indices` columns are `health status index uuid pri rep mapping_version`; `health` is `green`, as nothing is ever unassigned or a replica short. `health=green` keeps every row, `yellow` and `red` none, any other value is 400 as stock's `ClusterHealthStatus.fromString` refuses it.

No switch: the old answers were refusals, and the work is a sort and a column pick over rows already read.

## Acceptance criteria

- AC-1: `h` draws, in text and JSON, the columns it names by header, alias or glob, in its order, each once, headed by the name that chose them; a name no column has is dropped.
- AC-2: `s` sorts by named or aliased columns, `:desc` reversing, numbers numerically and `null` first, a later key breaking an earlier one's ties; an unknown key is refused with stock's words "Unable to sort by unknown sort key `<key>`".
- AC-3: an index row is `green`, `open`, name, uuid, declared shards, `0` replicas and the mapping version.
- AC-4: over REST, `_cat/indices`, `_cat/health` and `_cat/nodes` take `h` (aliases included) and `s`, an unknown sort key is 400, `_list/indices` takes `h` and answers `s` with 501, and `_cat/indices` filters by `health`.

## Tests

`crates/coordinator/tests/it/cat.rs` for the table; `crates/node/tests/it/cat_routes.rs` and `nodes_routes.rs` over a real server socket and the emulator.

## S3 request budget

Zero: rows the routes already read are picked and sorted in memory.

## Bounds

The selection is at most one entry a column; the sort keys are bounded by the parameter; rows are bounded as before (the pattern cap, a page's size).

## Risks

**Differs:** stock answers an unknown sort key with 500 (`UnsupportedOperationException`); this answers 400 with stock's words, so a client does not retry a request that cannot succeed. Cells are strings, so a sort compares numbers when both cells parse as numbers and text otherwise, where stock compares typed cells; a size such as `1kb` sorts as text.
