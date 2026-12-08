# Spec: alerting cluster-metrics (uri) inputs are refused

Compat gap AL-3: a monitor whose input is `{"uri": {...}}` (a cluster health, stats or settings read) was stored and then ran with no input result, so its trigger condition failed on every run and raised an ERROR alert: a silent difference. Stock 3.10.0 runs the API named by `api_type` in the cluster and hands the answer to the trigger as `ctx.results[0]` (recorded: `CLUSTER_HEALTH` gives the `_cluster/health` body).

## Decision

This node serves a search input and a document-level input only. A `uri` input is refused at create, update and execute by body with 501, naming the reason, instead of running as a broken monitor. Serving `CLUSTER_HEALTH` needs the node's health source inside the alerting service and its scheduler (a seam through the boot wiring, built later for the whole-cluster health); not built: no request cost is spent on a polled cluster API here until that seam exists.

## Acceptance criteria

- AC-1: a monitor with an input holding `uri` is refused 501 at create and at update, and nothing is stored.
- AC-2: a body `_execute` with such an input is refused the same way.
- AC-3: a monitor stored earlier with such an input answers the same 501 when it runs by id (the scheduler and workflows reach the same input read), instead of an ERROR alert on every run. It can still be read and deleted.

## Gaps

- `CLUSTER_HEALTH` with no path parameter is served since spec alerting-cluster-health; no other cluster-metrics monitor runs; stock runs `CLUSTER_HEALTH`, `CLUSTER_STATS`, `CLUSTER_SETTINGS`, `NODES_STATS` and the like.
