# PPL, slice 4: dedup

## Serves

[ADR 0082](../../adr/0082-sql-and-ppl-are-ported-natively-with-our-own-parser-and-a-pushdown-planner.md), order of work item 5. Builds on [ppl-select](../ppl-select/SPEC.md). The reference is the recorded `ppl-dedup` (stock 3.10.0): `source=compat-sql | dedup city | fields city`.

## Change

`dedup <field>` keeps the first document for each value of one field. It lowers the way stock does: a `composite` aggregation over the field (`missing_bucket` false, ascending, size 1000) with a `top_hits` of size 1 beneath it that returns the other columns. Documents with no value in the field are dropped. One field only, no count, no options, and nothing after it that needs the documents (`where`, `sort`, `stats`, `eval`): those are refused. The bucket cap is 1000; a field with more distinct values is paged by the composite `after` key like a grouped select.

## Acceptance criteria

- AC-1: `ppl-dedup` gives stock's rows and schema over the recorded documents (`crates/query/tests/it/recorded_ppl.rs`, no longer on its `LATER` list).
- AC-2: the body is `size` 0 with a `composite` of one `terms` source (`missing_bucket` false) and a `top_hits` of size 1 named `dedup`, asking `_source` only for the other columns; it holds no `script` key (`crates/query/tests/it/ppl_dedup.rs`).
- AC-3: a count (`dedup 2 f`), several fields, options (`keepempty=true`), and a `where`, `sort` or `stats` after it are a 400 and no search runs.
- AC-4: over a built index through the node, `dedup tag | fields tag, n` returns one row per tag carrying the first document's `n`.

## S3 request budget

Unchanged: a statement costs the search it pushes.

## Switch

None. These statements were 400s.

## Risks

- `top_hits` returns the first hit by score order, which matches stock's pick for an unsorted search.
