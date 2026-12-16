# 0212: Running searches are tasks of the live table, and a sweep cancels the ones whose client went

**Status:** Accepted after independent review, 2026-12-14 (two reviews, a third for the one split).

## Context

[ADR 0211](0211-a-search-carries-its-time-limits-in-a-thread-local-control.md) gave each `_search` a `Control` whose `cancel` had no caller outside tests. Stock lists every running search as a cancellable `indices:data/read/search` task and cancels it when its client's channel closes. The by-query task registry holds 32 entries of 64 KiB each, which cannot hold a node's search rate.

## Decision

- **A search is a task of the live table** ([ADR 0208](0208-live-queries-are-a-bounded-table-of-searches-running-now.md)), which already holds one bounded entry for each running search (`serverless.insights.live.max_tracked`). The entry also holds the search's `Control`, its owner and its client's connection. The task registry reads it through a trait (`SearchTasks`): it lists the searches beside the by-query tasks, reads and cancels one by id, and cancels a set by action. Peers already forward task calls to each other, so the cluster-wide list, the id routing and `wait_for_completion` come with it.
- **Ids.** `2^52 + (start second, 20 bits) * 2^31 + counter`, below 2^53: no clash with a by-query id (below 2^52) and none with a search of an earlier process within about 12 days.
- **Owner.** The user that sent the search, checked as for a by-query task.
- **Tracked whether or not insights are on**, since the table is what lists a task; `max_tracked` 0 turns tracking, and so search tasks, off.
- **Disconnect.** One thread a node wakes every `serverless.search.disconnect_check_millis` (500 ms) and peeks the connection of each search older than that: `recv(MSG_PEEK | MSG_DONTWAIT)`, which does not flip the socket's blocking mode (the old peek did, and was only safe while the serving thread waited). A closed connection cancels the search's control. `serverless.search.cancel_on_disconnect` (default **off**) switches it on.
- **HTTP/2 and HTTP/3.** The front bridges each stream to one loopback connection, and the node sees the client go as that connection closing. The front closed the connection's write half as soon as the request body was sent, which the node reads as gone, so it now keeps it open until the answer is in; and an HTTP/2 stream the client resets drops the loopback connection.
- **`_msearch`** is one task of action `indices:data/read/msearch`; cancelling it fails the items not yet run.

## Refused

- A task slot in the by-query registry for each search: 32 entries, 64 KiB each.
- A watcher thread or timer for each search: a thread for a request most searches never need watched.
- Checking the connection only at shard boundaries from the coordinator: a one-shard search and a long shard are never looked at, and the check would sit in the reader's path.
- Flipping the socket to non-blocking for the peek: a response being written at that moment could fail.

## Consequences

- Cost when the switch is on: one peek (about a microsecond, measured through a Python socket in the sandbox, provisional) per search older than the interval per pass; none for a search that ends sooner; one idle wake-up per pass.
- A cancel is met at the next check the reader makes. A one-shard search is only stopped before its shard opens, and a cancel that lands while its one shard runs does not change its answer, until the in-shard check lands.
- A client that half-closes after sending but still reads counts as gone; that is why the default is off.
- A bulk cancel cancels every match and names at most 256 in its reply; a listing names the 1,000 oldest.
- HTTP/3 clients that go are not seen (a reset stream does not drop the loopback connection).

## Decision record

Both reviewers chose the live table (Q1) and the single sweep (Q2), and accepted tracking without insights (Q4) with a fix for the empty source, now stated in the spec. They split on the default: one kept it on, one chose off until the half-close case is measured; a third review chose off, so it ships off. Defects found and fixed: a bulk cancel past the reply bound cancelled nothing and built every record before the check; listings were unbounded; ids could overlap across a quick restart; the sweep could count a search that had ended and left `cancelled` false. Not done: a per-search body note with insights off; HTTP/3 reset watching.
