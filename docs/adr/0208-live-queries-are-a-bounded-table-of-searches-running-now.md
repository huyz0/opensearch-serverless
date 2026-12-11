# 0208: Live queries are a bounded table of the searches running now

**Status:** Accepted after two independent reviews (2026-12-11), briefed with the diff and not the conclusion; their findings and the fixes are in the pull request.

## Context

[ADR 0206](0206-a-node-keeps-its-slowest-recent-searches-in-bounded-windows.md) and [ADR 0207](0207-cluster-wide-top-queries-ask-each-node-once-on-demand.md) answer which searches were slow. An operator also needs the searches that are slow now, before they end, on every node, narrowed to a tenant or caller id.

## Decision

- Each node keeps a table of its running `_search` requests, keyed by a counter, never by tenant or caller id: an entry is inserted when a search starts and removed by a guard when it ends, also on failure or panic. The table holds at most `serverless.insights.live.max_tracked` entries (default 10,000, dynamic, 0 off); a search past it runs untracked and is counted.
- An entry holds three short cut strings, the start time and the search's request tally, which is read when someone asks; nothing is computed for a search nobody asks about.
- The cluster-wide answer is the same `internal:serverless/insights/call` as ADR 0207, with the metric `live`, ranked by running time; the filters apply on each node before its cut, the same deadline, concurrency limit and size bounds apply.

## Refused

- Pushing running searches to one place: a request per search with no one looking.
- Cancelling from the list: out of scope; tasks are the cancel route.

## Consequences

- One insert and one removal under one lock per search (255 ns measured in a release build in the sandbox, provisional).
- The list is a snapshot built entry by entry, so a search ending meanwhile may show a running time past its end.
- The route shows query text to an all-access caller, as top queries do.
