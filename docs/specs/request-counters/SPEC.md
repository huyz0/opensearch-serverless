# Request counters

## Serves

Compat row S-44 (no request counters or latency anywhere), and the stock exporter's request metrics for [prometheus-metrics](../prometheus-metrics/SPEC.md). Scalability: a fixed number of series, never one per index, tenant or node.

## Change

The router takes an optional `RequestObserver` (`Router::with_request_observer`). After a routed request is answered, the server tells it the method, the matched route's pattern, the status and the handler's time. A node with store usage on installs one, `RequestStats`, and `GET /_prometheus/metrics` renders it:

- `oss_http_requests_total{kind}` counter.
- `oss_http_request_failures_total{kind}` counter: requests answered with a 5xx status. A 4xx is the caller's mistake and is not counted.
- `oss_http_request_duration_seconds{kind}` histogram, with buckets at 1, 5, 10, 25, 50, 100, 250, 500 ms and 1, 2.5, 5, 10 s, then `+Inf`, plus `_sum` and `_count`.

`kind` is one of `search` (`_search`, `_search/template`, `_msearch`), `bulk`, `write` (one document indexed, created, updated or deleted), `get` (a document by id, `_mget`) and `other`, taken from the route's pattern and method, so a request for a missing route is not counted. A request pays two relaxed atomic adds; a scrape reads 5 x 15 atomics.

Not here: per-index or per-tenant series (they would scale with indices), a kind per route, a `_nodes/stats` projection (the core API thread owns it; it can read the same counters), a counter for a handler that panics.

## Acceptance criteria

- AC-1: after known requests the scrape has `oss_http_requests_total` per kind equal to the number answered, and `_count` of each histogram equal to it.
- AC-2: the histogram is cumulative, ends at `+Inf` with the kind's count, and its `_sum` is the seconds spent.
- AC-3: only a 5xx status counts as a failure.
- AC-4: a request lands in the first bucket whose bound it does not exceed; one over 10 s lands in `+Inf`.
- AC-5: a route is told apart by method and pattern: `GET /{index}/_doc/{id}` is `get`, `PUT` is `write`, `/_bulk` is `bulk`.
- AC-6: the observer sees the status of a refusal (an error returned by the handler) and the time of the handler, not of the socket.

## Test plan

- AC-2 to AC-5: unit tests in `crates/node/src/request_stats.rs`.
- AC-1: `a_booted_node_counts_its_requests_by_kind_and_times_them` in `crates/node/tests/server/boot_usage.rs`.
- AC-6: `an_observer_sees_the_route_the_status_and_the_time` in `crates/rest/tests/it/observer.rs`.
- The scrape grammar test in `tests/metrics_route.rs` accepts the histogram type.

## S3 request budget

Unchanged: nothing here touches the store.

## Switch

None: two atomic adds a request and a fixed 75 atomics have no measurable downside; the series only exist on a node with store usage on, as the route does.

## Risks

The histogram's bounds are a contract once dashboards use them. The duration is the handler's, so a search parked by the queue is not timed while parked.
