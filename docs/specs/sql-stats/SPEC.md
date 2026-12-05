# Spec: SQL stats route

Stock clients and Dashboards read `GET /_plugins/_sql/stats` (docs.opensearch.org, sql-and-ppl/monitoring); it had no handler here. Statistics are per node, as stock says ("you receive metrics only for the node you're accessing"). The PPL endpoint shares this route in stock.

## Acceptance criteria

- AC-1: `GET /_plugins/_sql/stats` and its `_opendistro` twin answer the six stock keys `failed_request_count_cb`, `failed_request_count_cuserr`, `circuit_breaker`, `request_total`, `request_count`, `failed_request_count_syserr`: `request_total` counts every statement answered since the node started (SQL, PPL and explain), the `cuserr` count those answered 4xx, the `syserr` count those answered 5xx. No object-store request: the counters are atomics.
- AC-2: both routes have an authorization row, read as `cluster:monitor/state` (`every_registered_route_has_an_action_row`).

## Not covered

`request_count` equals `request_total`: the node keeps no interval to reset on. The circuit-breaker fields are always 0: the node has no SQL circuit breaker. Counters are not shared across nodes.
