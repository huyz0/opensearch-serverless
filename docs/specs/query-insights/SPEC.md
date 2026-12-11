# Query Insights on one node

## Serves

The goal "measure where search time goes", after the per-request profile ([search-profile](../search-profile/SPEC.md)): a node keeps its slowest recent searches, each with the same breakdown, so an operator finds which searches, which tenant and which caller made the time, without asking the caller to profile. Stock's `GET /_insights/top_queries` is the shape followed. Cluster-wide views (scatter-gather over nodes) and the per-node legs of a search are later slices; this one is one node.

## Change

A node records every `_search` it answers (over one index, several or an alias, by `_search` or a point in time; not `_msearch` items, scroll pages or `_count`) into bounded in-memory windows.

- Each record is a fixed summary: time of the search, node id, `took_in_nanos`, `source` (`memory`, `store`, `cold_open`), the phases (`coordinate`, `shard_wait`, `reduce`), the store thread time and its GET, GET-range, HEAD counts and bytes, status, the index expression (cut at 128 bytes), the tenant of its index, the `X-Opaque-Id` header (cut at 128 bytes), a `trace_id` (empty until a request has one) and the start of the body (cut at 2,048 bytes).
- Per window the node keeps the top `serverless.insights.top_n_size` records for each of three metrics: `latency` (`took_in_nanos`), `io` (store thread time) and `bytes` (store bytes read). A record that makes none of them is dropped without being built, so a search that is not in a top list allocates nothing.
- Per tenant the node keeps the worst 3 records by latency of the current window, for at most `serverless.insights.tracked_tenants` tenants; when the limit is reached, the tenant whose worst search is the least is dropped for a tenant with a worse one. `X-Opaque-Id` and tenant are never the key of anything unbounded, and never a Prometheus label.
- A window lasts `serverless.insights.window_millis`; the node keeps the current one and `serverless.insights.windows` closed ones.
- `GET /_insights/top_queries?type=latency|io|bytes&size=N&tenant=T&opaque_id=O` answers the records of the kept windows for that metric, worst first, those of tenant `T` and header `O` only when named, in stock's `top_queries` array with `timestamp`, `node_id`, `indices`, `source` (the start of the body as a string, not an object, because it is cut), `search_type`, `measurements` (`latency`, `io`, `bytes` as `{number, count, aggregationType}`), `phase_latency_map` (`coordinate`, `shard_wait`, `reduce` in milliseconds), `labels` (`X-Opaque-Id`), and an `x_serverless` member with the nanosecond breakdown, store counts, `tenant` and `trace_id`. The filters apply to the kept records before the answer is cut to `size`: a tenant's own list keeps its worst searches even when others' fill the global lists, an `opaque_id` filter sees only what the global lists and tenant lists kept.
- Settings, persisted and dynamic: `serverless.insights.enabled`, `.window_millis` (default 60,000), `.windows` (default 5), `.top_n_size` (default 10, at most 100), `.tracked_tenants` (default 1,000, 0 turns the per-tenant lists off).

Not in this slice: per-request CPU and memory (needs a thread CPU clock, which the tree has no safe way to read), grouping by query shape, the cluster-wide view, the per-peer legs, exporters. `type=cpu` and `type=memory` answer 400 until then.

## Acceptance criteria

- AC-1: with insights on, a search is recorded and `GET /_insights/top_queries` answers it with its indices, tenant, opaque id, source text and a breakdown whose phases are the profile's.
- AC-2: a window keeps at most `top_n_size` records for each metric, the worst first; a record worse than none kept is not built.
- AC-3: a window past `window_millis` is closed, and at most `windows` closed ones are kept; the oldest is dropped.
- AC-4: a `tenant` filter answers that tenant's worst searches even when other tenants' slower ones fill the global lists; `opaque_id` and `tenant` narrow the answer, and both together answer only records that match both.
- AC-5: at most `tracked_tenants` tenants have a list; a search of an untracked tenant that is not worse than the weakest tracked tenant's worst is not built.
- AC-6: with insights off, nothing is recorded and the route answers an empty list; `type=cpu` is 400.
- AC-7: recording a search costs, in a release build on the sandbox, less than 5 microseconds (provisional); the figure is in the evidence line. The route `GET /_insights/top_queries` is not itself recorded, and a refused `type` or `size` answers 400.

## Test plan

- AC-2 to AC-5: unit tests in `crates/node/src/insights.rs`.
- AC-1, AC-6: `crates/node/tests/it/insights_route.rs` against a booted node.
- AC-7: ignored measurement `recording_cost` in `insights.rs`.

## S3 request budget

None: memory only, no blob request.

## Switch

`serverless.insights.enabled`, dynamic. Default decided by the AC-7 measurement: on when recording costs under 5 microseconds a search and no request is added, as the build rule asks.

## Risks

Memory is bounded by `(3 * top_n_size + 3 * tracked_tenants) * (windows + 1)` records of about 3 KiB at most: with defaults about 20 MiB at the worst, usually a tenth. The body start may carry what a caller put in a query; it stays in memory, is not written anywhere, and is served only by this route, which goes through the same authorization as every other route.
