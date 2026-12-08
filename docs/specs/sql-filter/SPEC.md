# SQL request filter

`{"query": "...", "filter": {query DSL}}` narrows a SQL statement as the stock plugin does (stock 3.10.0 recorded: a plain select is narrowed and ANDed to its WHERE; `count(*)` and `GROUP BY` answer as if no filter were sent).

## Acceptance criteria

- AC-1: a statement that reads rows (plain select, window functions) searches with `bool{must:[its WHERE], filter:[the filter]}`, or `bool{filter:[the filter]}` with no WHERE.
- AC-2: a statement that reads aggregations or constants is searched as without the filter, as the plugin does.
- AC-3: a `filter` that is not an object is 400 and runs no search; a null `filter` is none. A join and PPL refuse a filter (400 `UnsupportedOperationException`) rather than answer rows it excluded.
- AC-4: a page cursor carries the filter, so every page searches with it.

A filter holding a `script` query runs only with `serverless.scripting.painless.native_compile` on, as a WHERE function does. **Differs:** a non-object filter is 400 (stock: 500 `JSONException`).
