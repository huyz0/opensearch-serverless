# Running searches are tasks, and a client that disconnects cancels its search

## Serves

[search-limits](../search-limits/SPEC.md) left two gaps: a plain `_search` is not a task, so `GET /_tasks` does not list it and `POST /_tasks/_cancel` cannot reach it; and a client that disconnects does not stop it. Stock lists every running `indices:data/read/search` task (cancellable) and cancels its search when the client's channel closes. Builds on [query-insights-live](../query-insights-live/SPEC.md) (the bounded table of running searches) and [node-tasks](../node-tasks/SPEC.md) (the task routes). [ADR 0212](../../adr/0212-running-searches-are-tasks-of-the-live-table.md).

## Change

- **Listed.** A `_search` or `_msearch` that the live table tracks (`serverless.insights.live.max_tracked`, default 10,000; 0 tracks none, so lists none) is a task of action `indices:data/read/search` (`_msearch`: `indices:data/read/msearch`), type `transport`, `cancellable: true`, listed by `GET /_tasks` and `_cat/tasks` and read by `GET /_tasks/{node}:{n}` (`completed: false`), on every node, so `nodes=_all` and the other node selectors reach them across the cluster as they reach by-query tasks. The description is `indices[<expression>], source[<body, cut>]`; `X-Opaque-Id` is the task's header. A search is tracked whether or not insights are on (with insights off its description has an empty `source[]`, as the body is only noted for insights). A listing names the 1,000 oldest searches.
- **Ids do not clash.** A search's task number is `2^52 + (start time in seconds, 20 bits) * 2^31 + a counter`, below 2^53 so a JSON client reads it exactly; a by-query task counts up from the start time in milliseconds (below 2^52), so the two ranges never meet, and a restart within about 12 days never reuses a number. The 32-slot by-query registry is not used and its bounds do not apply: the live table's bound does.
- **Same owner visibility.** A search belongs to the user that sent it (the empty user when security is off). A task listing, a read or a cancel by another user, or by a peer that names no viewer, does not see it, exactly as for a by-query task.
- **Cancelled.** `POST /_tasks/{id}/_cancel`, `POST /_tasks/_cancel` with the `actions`, `nodes` and `task_id` selectors, and `wait_for_completion=true` reach a search as they reach a by-query task, and call `Control::cancel` on the search's control: it stops at its next check and answers 400 `task_cancelled_exception`. A search cancelled twice reports its first cancellation time. A bulk cancel cancels every match but names at most 256 records in its reply, and says how many it left out in `x_serverless_omitted_tasks`. A search that already ended is `404` by id and is not in a bulk answer.
- **Disconnect.** One node-wide thread sweeps the searches that have run longer than `serverless.search.disconnect_check_millis` (default 500, at least 50, dynamic) and cancels each whose client closed its connection (a half-close counts as closed). The sweep is one non-blocking `recv(MSG_PEEK)` a long search a pass: no request, no thread a search, nothing for a search shorter than the interval. `serverless.search.cancel_on_disconnect` (persisted, dynamic, default `false`) switches it on: a client that half-closes after sending but still reads its answer would lose its search, and that case is not measured, so it is on only by choice (two of three reviews). Over HTTP/2 the front closes its loopback connection to the node when the client resets the stream or closes the connection, and keeps the upstream connection open while the request is waiting for its answer, so the node sees the same close. `GET /_insights/live_queries` reports `x_serverless_disconnected`, the searches cancelled this way since the node started.
- Not here: a cancel stops a search at the next check the reader makes (a shard boundary until the in-shard check lands); a search the table does not track (past `max_tracked`, or with 0) is neither listed nor cancelled; HTTP/3 is not watched; scroll pages and `_count` are not searches here.

## Acceptance criteria

- AC-1: a running `_search` is listed by `GET /_tasks?actions=indices:data/read/search*` with `cancellable: true`, its opaque id, its indices and its source, and read by `GET /_tasks/{id}`; it is gone from both once it has answered.
- AC-2: `POST /_tasks/{id}/_cancel` on a running search answers the task with `cancelled: true`, and the search answers 400 `task_cancelled_exception`; the id of a finished search is 404.
- AC-3: `POST /_tasks/_cancel?actions=indices:data/read/search*` cancels every matching search of the caller and no by-query task of another action.
- AC-4: a search's id is above 2^52 and below 2^53, and never equals a by-query task's id on the same node.
- AC-5: a search is visible to, and cancellable by, only the user that sent it; a call that names no viewer sees none.
- AC-6: `nodes=_all` lists the searches of the peers it asks, and a cancel by the id of a peer's search reaches that peer.
- AC-7: a search whose client closed its connection is cancelled by the sweep once it has run past the interval; one whose client is still connected, one shorter than the interval and one on a node with `cancel_on_disconnect` off (the default) are not.
- AC-8: a booted node cancels a slow search by id and by disconnect, and the disconnect is counted in `x_serverless_disconnected`.
- AC-9: over HTTP/2 a request whose body has been sent does not look closed to the node, and a stream the client resets closes the loopback connection.
- AC-10: the check does not flip the socket's blocking mode, so a response being written is not disturbed by a check made at the same time.
- AC-11: `serverless.search.cancel_on_disconnect` and `serverless.search.disconnect_check_millis` are registered, dynamic and node scope, and the check reads them every pass.
- AC-12: an `_msearch` is one task: cancelling it fails the items not yet run with `task_cancelled_exception`.

## S3 request budget

None: the table, the sweep and the task answers read memory and sockets only. Idle nodes make no request and an idle table costs one wake-up of the sweep a pass (one thread, no allocation when the table is empty).

## Switch

`serverless.search.cancel_on_disconnect`, default off until the half-close case is measured: the sweep costs one peek a long-running search a pass (ADR 0212), but a client that shuts its write side after sending and still reads is read as gone.

## Tests

`crates/node/tests/server/boot_search_tasks.rs`, `crates/node/src/insights_live_tests.rs`, `crates/node/src/by_query/tasks/searches_tests.rs`, `crates/rest/src/peer.rs` and `crates/edge` (HTTP/2 front test).
