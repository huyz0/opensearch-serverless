# Live queries

## Serves

The goal "measure where search time goes" for a search that is slow now: an operator lists the searches running on the cluster this moment, longest first, narrows them to a tenant or a caller id, and sees for each the node it runs on, how long it has run, and whether it is still coordinating or has gone to the shards, with the store reads it has made so far. Extends [query-insights](../query-insights/SPEC.md) and [query-insights-cluster](../query-insights-cluster/SPEC.md).

## Change

`GET /_insights/live_queries` answers the `_search` requests running now, in this node and, as the top queries do, every other node (`local=true`, `group_by`, `tenant`, `opaque_id`, `size` as there; no `type`). The answer is `{"_nodes":{..},"live_queries":[..]}` (or `groups`), longest running first. Each entry: `id` (`node:number`, unique while it runs), `node_id`, `timestamp` (start, ms since the epoch), `indices` (cut at 128 bytes), `source` (the start of the body once read, cut at 2,048 bytes), `labels.X-Opaque-Id`, and `x_serverless`: `running_time_in_nanos`, `phase` (`coordinating` until the search first fans out over shards, `shards_or_merge` after), `source` (`memory`, `store` or `cold_open` as far as it has gone), `tenant`, and `store` with `time_in_nanos`, `get`, `get_range`, `head`, `bytes_read` so far.

- A node tracks at most `serverless.insights.live.max_tracked` running searches (default 10,000, 0 turns live tracking off, at most 100,000); one past it runs untracked and is counted in `x_serverless_untracked`; a cluster-wide answer carries the count of the node asked only, a peer's is in its `local=true` answer. Tracking is a table keyed by a counter, never by tenant or caller id, so its size is bounded by the searches running.
- The cluster-wide call is the same `internal:serverless/insights/call`, with the metric `live`; the filters apply on each node before its cut.
- Tracking costs one insert and one removal under one lock for each search and three short strings; it is on when `serverless.insights.enabled` is and `max_tracked` is above 0.

Not in this slice: cancelling a listed search, `_msearch` items, scroll pages and `_count`, which are not recorded as top queries either.

## Acceptance criteria

- AC-1: a search running when the route is asked is listed with its indices, opaque id, body start, a running time that grows, and `coordinating` or `shards_or_merge`; it is gone from the list when it ends, also when it fails.
- AC-2: the list is longest running first, cut to `size` after the `tenant` and `opaque_id` filters.
- AC-3: past `max_tracked`, a search is not tracked, is counted, and runs as it did; 0 tracks none.
- AC-4: asked of one node of three, the answer lists the running searches of every node with their `node_id`, and `_nodes` counts them; `local=true` lists this node's only.
- AC-5: `group_by` groups the listed searches as for top queries.
- AC-6: tracking one search costs, in a release build on the sandbox, less than 2 microseconds beyond the top query recording (provisional; the figure is in the evidence line).

## Test plan

- AC-1 to AC-3, AC-5: unit tests in `crates/node/src/insights_live.rs` and `insights_live_tests.rs`.
- AC-1, AC-4: a writer and two search nodes in `crates/node/tests/it/insights_cluster.rs`, a cold search of each (it takes tens of milliseconds at the rig's store latency) listed while it runs.
- AC-6: ignored measurement `tracking_cost`.

## S3 request budget

None.

## Switch

Follows `serverless.insights.enabled`, with `serverless.insights.live.max_tracked` (dynamic) to turn it off alone. On by default if AC-6 holds.

## Risks

The list is a snapshot taken entry by entry under the lock: a search ending while it is built may be listed with a running time past its end. The body start of a running search is visible to an all-access caller, as for top queries.
