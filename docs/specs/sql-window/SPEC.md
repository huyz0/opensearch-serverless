# Spec: SQL window functions

Compat gap (report, SQL): `rank() over (order by age)` was refused. Recorded on stock 3.10.0 (`fixtures/sql`, cases `window*`): the plugin runs one search sorted by the partition field then the order field (a missing value first when ascending, last when descending; one page of 10,000 rows) and computes the function over that page; the answer lists the rows in the sorted order, and a column is named as the function was written (`rank() over (order by age)`) unless it has an alias. `rank`, `dense_rank` and `row_number` count places within the partition; `count`, `sum`, `avg`, `min` and `max` over a partition (or `over ()`) give the partition's aggregate (nulls skipped, null when no value). `lag`, `ntile` and the like are a 400 `Illegal SQL expression : <statement>` (ParserException) in stock.

## Decision

The same in memory pass the PPL window commands use, over one search page: the search is sorted as above, sized `size_limit` plus one, and a result past `size_limit` rows is refused ("narrow it with WHERE": no fallback reading past the page, as the crate rules require); the cost is one search whatever the data holds. Column types are as recorded: ranks `integer`, `count` `long`, `sum` the field's integer type (`integer` for an integer field, as stock, not PPL's `long`), `avg` `double`, `min`/`max` the field's type.

One partition field and one order key (`ASC`/`DESC`, no `NULLS`); windows of one statement share the partition and the order key (a window without an order joins one with it). Refused with the construct named: an aggregate with an `ORDER BY` in its `OVER` (a running frame, not recorded), a ranking function without one, `ORDER BY`, `LIMIT`/`OFFSET`, `GROUP BY`, `DISTINCT` or an expression beside a window, any other window function (stock's own error text).

## Acceptance criteria

- AC-1: `rank`, `dense_rank` and `row_number` give places and ties within a partition, restarting at 1 for each.
- AC-2: `count(*)`, `sum`, `avg`, `min`, `max` over a partition or `over ()` give the partition's aggregate for every row.
- AC-3: the search is sorted by the partition then the order (missing first ascending, last descending), sized one past the cap; columns are named as written or by alias; the table alias is dropped.
- AC-4: the constructs above are refused 400 naming the construct, before any search.
- AC-5: a result past the cap is refused; the rows of the page are never cut.
- AC-6: through `_plugins/_sql` a window is one search and answers the JDBC shape; an unknown function is stock's ParserException and runs no search.
- AC-7: the recorded `window*` statements give stock's rows and schema.

## Gaps

- A running aggregate (`sum(age) over (order by age)`) answers in stock; its frame (ties, null order) is not recorded, so it is refused here.
- `fetch_size` and `cursor` do not apply: the whole page is one answer. Partition by or order by two fields, and several different orders in one statement, are refused.
- Row order among ties follows the search's index order, as stock's does; the recorded comparison of an `ORDER BY`-less window is order-insensitive.
- AC-8: an aggregate with an `ORDER BY` in its `OVER` (`sum`, `count`, `avg`, `min`, `max`) runs over the partition's rows up to and including every row that ties with this one on the order key, as stock's default frame does; the search is sorted as for a ranking window. An explicit frame (`ROWS`/`RANGE BETWEEN`) stays a refusal. The rows are in memory, so the cost is bounded by the page cap.
