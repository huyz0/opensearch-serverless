# 0124: SQL cursors hold no state on the node

**Status:** Accepted after two independent reviews, 2026-12-04. Each reviewer was briefed with the code and the options, not the author's choice, and both picked the same one.

## Context

The stock SQL plugin pages with `fetch_size` and a `cursor`, and frees it with `POST /_plugins/_sql/close`. A server-held cursor needs state that outlives a request.

## Decision

1. The cursor is the statement, the page size and the offset, in hex. Each page parses, authorises and plans the statement again and cuts the result to the page, so any node serves any page and a forged cursor grants nothing the statement would not.
2. `close` answers `{"succeeded":true}` for a well-formed cursor and 400 otherwise; there is nothing to free.
3. A cursor on anything but a SQL SELECT in `jdbc` form (PPL, explain, csv, DESCRIBE, join) is 400; `fetch_size` on those is ignored.
4. `total` is the rows of the page.

## Alternatives rejected

- Server-held state: needs a durable store or node affinity and costs requests while idle; nodes own nothing.
- Refusing `fetch_size`: breaks clients that page by default.

## Consequences

- Reading N rows in pages of F costs about N/F executions of the search chain; no snapshot, so rows may shift between pages. Both are in the spec.
- A cursor is about twice the statement's size.
- No object-store request beyond the searches themselves.

## Reviewers

Both picked the stateless cursor. Their blocking findings were fixed: a cursor on a non-paging route was silently unpaged (now 400), and `total` changed between pages (now the page's rows). Cost, no-snapshot and cursor-size notes are in the spec.
