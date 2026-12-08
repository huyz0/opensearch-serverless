# Spec: SQL JOIN

Compat gap (report, SQL): a SQL `JOIN` was refused. Recorded on the stock 3.10.0 SQL plugin (`fixtures/sql`, cases `join` and `left-join`): `SELECT a.name FROM i a JOIN j b ON a.name = b.name` answers the matching rows, a `LEFT JOIN` also answers the unmatched left rows with null right columns; the plugin reads one block of up to 10,000 rows a side, hashes the first and probes with the second, and keeps the top `plugins.query.size_limit` rows. Columns are named as written (`a.name`).

## Decision

`[INNER | LEFT [OUTER]] JOIN` of two indices on one or more equalities of a field of each side, run as the PPL join already is (spec ppl-join): one search a side of at most 9,999 rows (a result window of 10,000 with one row to detect overflow), a hash join in memory, and the first `size_limit` rows kept unless the statement has `LIMIT` (and `OFFSET`). A side with more rows is refused ("narrow it": no fallback reading past the block, as the crate rules require). The select list names fields (`a.f`, or `f` when only one side has it), without `AS` or functions; columns are named as written.

Refused with the construct named: `WHERE`, `GROUP BY`, `HAVING`, `ORDER BY`, a third table, `RIGHT`/`FULL`/`CROSS` joins, `*`, `AS` on a column, conditions that are not an equality of one field of each side, two sides with one name. The stock plugin applies per-table `WHERE` and `ORDER BY`; those are the next slice.

## Acceptance criteria

- AC-1: an inner join answers the matching rows (a left row once per right match), columns named as written, the keys written in either order, with `INNER` and `AS` accepted.
- AC-2: a left join also answers each unmatched left row with nulls for the right columns.
- AC-3: `LIMIT n`, `LIMIT n OFFSET m` and `LIMIT m, n` cut the joined rows.
- AC-4: the constructs above are refused 400 naming the construct, before any search.
- AC-5: through `_plugins/_sql` a join is one search a side and answers the JDBC shape; a refusal runs no search.
- AC-7: each side is one search of 10,000 rows (a block of 9,999 and one to detect overflow); a side past the block is refused; the rows built stop at the rows kept (many to many cannot build more), and an explicit `LIMIT` is clamped to `size_limit` as a plain select's is.
- AC-8: tables may go without aliases (the table name qualifies), qualifiers match in any case, and a statement cut anywhere is an error.
- AC-6: the recorded statements `join` and `left-join` give stock's rows.

## Gaps

- Row order: stock emits matches in probe order and unmatched rows in hash order; here left-row order (matches and unmatched interleaved). A statement without `ORDER BY` has no order in SQL, and the recorded comparison is order-insensitive.
- A join reads each side whole to the block: its cost is two searches of up to 9,999 rows, bounded, never scaling with time.
- `fetch_size` and `cursor` are not applied to a join: the whole kept result is one page (JDBC drivers that send `fetch_size` still get their rows). Keys are compared by their JSON text, so a numeric key on one side and a string key on the other do not match; stock's behaviour for mixed key types is not recorded. The block is a constant (stock's own block size) with no setting: it costs two bounded searches and has no downside to switch off; a result window below 10,000 refuses the join with the engine's own error.
- Stock's `raw` format errors on a null join column (a plugin bug); not copied.
