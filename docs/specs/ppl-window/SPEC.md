# PPL, slice 8: trendline, streamstats and eventstats

## Serves

[ADR 0082](../../adr/0082-sql-and-ppl-are-ported-natively-with-our-own-parser-and-a-pushdown-planner.md), order of work item 5; the owner chose in-memory window operators capped at one row page. The references are the recorded `ppl-trendline`, `ppl-trendline-sorted`, `ppl-streamstats`, `ppl-streamstats-running`, `ppl-streamstats-window`, `ppl-eventstats`, `ppl-eventstats-by`, `ppl-eventstats-head-before` and `ppl-eventstats-head-after` (stock 3.10.0).

## Change

Three commands compute a value for each row from its neighbours or its group:

- `trendline sma(<n>, <field>) as <name> [sma(...) as ...]...`: the mean of the last `n` rows that have the field, null until `n` of them have been seen; rows without the field are dropped first, as the plugin does.
- `streamstats [window=<n>] <aggs>`: `count`, `sum`, `avg`, `min`, `max` over the rows so far, or over the last `n` rows; a null value is skipped by every function but `count()`.
- `eventstats <aggs> [by <field>]`: the same functions over every row of the group; with a `by` the rows are listed group by group, a missing key first, as the plugin lists them.

The search is the plain select's, with the fields the windows read in `_source`, ordered by index order unless a `sort` came before. The window runs in memory over the rows that come back, so the result must fit the node's row cap: the search asks for one row more than the cap, and a result that does not fit is a 400 telling the caller to add a `where` or a `head`, never a cut answer. A `head` before the command bounds the rows and is the search's own size; a `head` after it keeps rows of the computed result. Only `fields` and `head` may follow a window command; a `where`, `sort`, `stats`, `eval`, `parse`, `fillnull`, `flatten` or `rename` after one, a window after `stats`, `dedup` or `fillnull`, a window over a text or non-numeric field, `wma`, `streamstats ... by`, `current=` and `global=` options, and a mix of the three commands are 400s. A trendline needs a name.

## Acceptance criteria

- AC-1: the nine recorded statements give stock's rows and schema (`crates/query/tests/it/recorded_ppl.rs`, off its `LATER` list).
- AC-2: the search body is the plain select's apart from `_source`, the one-more size and the `_doc` order, with no `script` key and no aggregation (`crates/query/tests/it/ppl_window.rs`).
- AC-3: a result with more rows than the cap is refused and one with exactly the cap is answered; a `head` before the command lifts the check, and a `head` after it keeps rows of the computed result (`ppl_window.rs`).
- AC-4: the refusals above are 400s and no search runs.

## S3 request budget

Unchanged: a statement costs the search it pushes.

## Switch

None. These statements were 400s.

## Risks

- `eventstats ... by` lists rows sorted by the group key as the one recorded case shows (strings and numbers; nulls first); other key types are unrecorded.
- A `streamstats` over rows in index order is the plugin's scan order on a one-shard index; on many shards the plugin's own order is not defined either.
