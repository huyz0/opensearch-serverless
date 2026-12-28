# PPL, slice 10: join and lookup

## Serves

[ADR 0082](../../adr/0082-sql-and-ppl-are-ported-natively-with-our-own-parser-and-a-pushdown-planner.md). The references are the recorded `ppl-join` and `ppl-lookup` (stock 3.10.0). Huy chose a hash join in memory with one row page a side.

## Change

`join [type=inner|left] left=<a> right=<b> on <a.f> = <b.g> [and ...] <index>` and `lookup <index> <field> [as <source field>] [, ...]` read the other index with one search and join it to the left rows in memory. Both searches go in the same round, so a join adds no round trip, and a statement costs exactly its two searches and the two mapping reads. Each side reads one page of rows (the row cap): a side with more rows than the cap is a 400 that says to narrow it with `where` or `head`, never a cut answer. A `head` before the join sets the left search size and lifts the left check.

- A key that is null or missing matches nothing. A left join keeps the left rows that match nothing, with nulls for the right side. Duplicate right keys expand into rows, in right order after left order.
- `lookup` is a left join that answers a row for each match (recorded once the lookup index held a repeated key: `bob` twice); a name in both indices takes the right value when a row matched.
- Only `fields` and `head` may follow, and a `fields` list is required, because the right columns are unknown without it. A name in both indices needs its alias in a `join`. At most 4 keys.
- `type=right`, `full`, `semi` and `anti`, a join after a command that shapes the rows, an alias-less join and a `lookup` output list (`replace`, `append`) are a 400.

## Acceptance criteria

- AC-1: `ppl-join` and `ppl-lookup` give stock's rows and schema (`crates/query/tests/it/recorded_ppl.rs`, both leave `LATER`).
- AC-2: each side asks for its keys and kept columns, one page a side; a statement costs two searches and two mapping reads, and a denied index runs nothing (`crates/query/tests/it/ppl_join.rs`, `crates/node/tests/process_defaults/sql_routes.rs`).
- AC-3: inner, left, duplicate, null-key, `head` and `lookup` behaviour above (`crates/query/tests/it/ppl_join.rs`).
- AC-4: a side past one page is a 400, and a `head` before the join lifts the left check.
- AC-5: the refusals above, and `plan` of a join is refused.

## S3 request budget

Two searches in one round and two mapping reads, each costing what the equal `_search` and mapping read cost; no other request. The depth is unchanged.

## Switch

None. These statements were 400s.

## Risks

- The recorded corpus has one inner join and one lookup, so left join, duplicates, null keys and the shared-name rule are asserted here, not recorded.
- Numbers compare by their JSON text, so `1` and `1.0` do not match.
- The right search reads one page unfiltered, so a large right index is a 400 until a filter (`where` on the right side) exists.
