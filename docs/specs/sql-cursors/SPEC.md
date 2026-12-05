# SQL `fetch_size` and cursors, held by the client

## Serves

Stock-client compatibility sweep, gap SQL-3 (high impact). The SQL JDBC and ODBC drivers and Query Workbench send `fetch_size` and follow the `cursor` of each page, closing it with `POST _plugins/_sql/close`. Here `fetch_size` was read and ignored, a `cursor` in a body was refused 400, and `_sql/close` had no route, so a driver paging a result broke on its first page.

## Change

`{"query": "...", "fetch_size": n}` with `n` above 0, on a SQL (not PPL) request in the default `jdbc` format, answers the first `n` rows of the result and, when more follow, a `cursor` after the `schema` member, with `total` and `size` the rows of the page. `{"cursor": "..."}` answers the next page. The last page has no `cursor`. `POST /_plugins/_sql/close` (and the `_opendistro` twin) with a valid cursor answers `{"succeeded":true}`.

- **Stateless.** A cursor is `d:` and the hex of `{"q": statement, "f": fetch_size, "o": offset}`. A page is the statement run again, its result cut at the offset and the page size. Nothing is kept on any node between requests, so any node serves the next page and an idle cursor costs nothing.
- **Re-authorised each page.** The statement is parsed, its index names checked against the caller's permissions and planned on every page, exactly as a fresh request, so a cursor holds no permission and a forged cursor is no more than a statement the caller could have sent.
- A result is at most `plugins.query.size_limit` rows (200 by default), so a page's search is bounded as the unpaged one is.
- **Differs (scalable subset):** stock keeps a scroll on the shard for the cursor's life and reads each page from it; here each page re-runs the statement (one search, as the unpaged statement), so a result changing between pages can shift rows between pages, and paging cannot reach past `size_limit` rows. Closing a cursor frees nothing, and a closed or stale cursor still reads. `fetch_size` is ignored, as before, for PPL, `csv`, `raw`, `_explain` and statements that are not a `SELECT` over indices; `filter` and `parameters` are refused ([sql-body-keys](../sql-body-keys/SPEC.md)).
- A malformed or unknown `cursor` and a `fetch_size` that is not a non-negative integer are 400 before any search.

## Acceptance criteria

- AC-1: with `fetch_size` 2 over a five-row result, three pages answer rows 1-2, 3-4 and 5 in order, `total` and `size` are the rows of the page, and the last has none.
- AC-2: a result of at most `fetch_size` rows, `fetch_size` 0 and no `fetch_size` give the whole result and no cursor.
- AC-3: each page makes one search and the node keeps nothing between pages.
- AC-4: a malformed cursor, a negative or non-integer `fetch_size` are 400 and run no search; `_sql/close` answers `{"succeeded":true}` for a valid cursor and 400 for another, and a closed cursor still reads.
- AC-5: `fetch_size` is ignored for `format=csv` and for PPL. A `cursor` sent there is 400.
- AC-6: the close routes have rows in the authorization table (`every_registered_route_has_an_action_row`).

## Test plan

`crates/node/tests/server/sql_cursor.rs` (AC-1 to AC-5); AC-6 by the existing route-table test.

## S3 request budget

A page is one search of the statement, as the unpaged statement: no row in the request budgets changes. `close` and an invalid cursor make no request. Idle: zero.

## Switch

None: a request with `fetch_size` was served unpaged before and a cursor was refused; a request without them is unchanged. The routes follow `serverless.sql.enabled`.

## Costs and limits

- Each page re-runs the statement, so reading N rows in pages of F costs about N/F full executions of its search chain: the price of holding no state. A client that wants the whole result sends no `fetch_size`.
- Rows can change between pages and there is no snapshot; without `ORDER BY` the order is not guaranteed.
- A cursor is the statement in hex, so a statement near the request-size limit yields a cursor the next request refuses with 413.
- `total` is the rows of the page, as the plugin writes it.
- A `cursor` sent for anything but a SQL SELECT answered as `jdbc` (PPL, explain, `format=csv`, DESCRIBE, joins) is 400, never an unpaged answer.
