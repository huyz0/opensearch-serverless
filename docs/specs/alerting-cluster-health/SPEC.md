# Spec: alerting CLUSTER_HEALTH inputs

Compat gap AL-3 (rest): stock 3.10.0 runs the cluster API a monitor's `uri` input names and hands the answer to the trigger as `ctx.results[0]` (spec alerting-uri-input records `CLUSTER_HEALTH` giving the `_cluster/health` body). Cluster-metrics monitors are the usual way to alert on cluster health.

## Decision

`CLUSTER_HEALTH` over the whole cluster (no `path_params`) is served: the input answers the same body `GET /_cluster/health` gives with no index, read from the node's health source with no store request (the node count comes from the membership's last refresh). A path parameter (an index name) is refused 501, because it would cost a descriptor and head reads on every run; every other `api_type` stays refused (spec alerting-uri-input). The health source exists only after the routes are mounted, so the service reads it through a slot set when the health routes are registered; a node without one answers 501 when the monitor runs.

## Acceptance criteria

- AC-1: a monitor with a `CLUSTER_HEALTH` input and no path parameter is stored.
- AC-2: running it (by body) answers `input_results.results[0]` as the cluster health body, the value a trigger reads as `ctx.results[0]`.
- AC-3: a path parameter, another `api_type`, a path parameter that is not text, or a monitor type other than query-level, is refused 501 at create.
- AC-4: with no health source the input answers 501 when it runs.
- AC-5: a source that cannot answer gives 503, not the refusal.

## Gaps

- The body is this node's (`status_scope`, `replication`, no per-index data), a superset of stock's fields; `CLUSTER_STATS`, `CLUSTER_SETTINGS`, `NODES_STATS` and the other api types are not served.
- A trigger reading `ctx.results[0]` is not exercised end to end (Painless is off by default); the input result is. Membership unreadable reads as `red`.
