# Known gaps

What a stock OpenSearch client may send that this system refuses or answers differently, and why it is left. Each is a named refusal, not a silent difference. The full per-route detail is in [OpenSearch compatibility](../compatibility.md). A gap is left when closing it would not scale to millions of indices and thousands of nodes, would give a wrong answer, or has too little use to pay for its cost.

## Index state management

- **`close`, `open`:** refused at policy put. Mapping them to read and write blocks would be refused at open only: a shard already open on a node keeps serving until it is evicted, so the index would stay readable after `close`. Serving them needs held readers to drop on a settings change, which has a request-cost question of its own. Use `read_only` to stop writes.
- **`shrink`:** refused. It copies an index to fewer shards, which a node does not own here.
- **`force_merge`, `index_priority`, `allocation`:** accepted and skipped (setting `serverless.ism.actions.accept_noop`), as they only tune cost or placement.
- **`drop` processor in ingest:** refused until processors accept an `if` condition.

## Alerting

- **Cluster-metrics inputs:** only `CLUSTER_HEALTH` is served. `CLUSTER_STATS`, `CLUSTER_SETTINGS` and `NODES_STATS` are refused 501, since the router has no in-process dispatch.
- **Workflows:** a delegate that chains to an earlier query-level delegate is refused at put. Doc-level checkpoints are kept per monitor, not per (workflow, delegate).

## SQL and PPL

- **Subqueries and `UNION`:** not served. Stock answers them oddly or fails with an internal error.
- **Window frames:** an explicit `ROWS` or `RANGE` clause is refused. The running frame (aggregate with `ORDER BY`) is served.
- **Joins:** two sort keys and an `OR` across tables are refused, as stock handles them by quirk.
- **`regex`, `rex`:** refused. the two regular-expression dialects differ.
- **`stats by span()`:** time units other than fixed `d`, `h`, `m`, `s` and calendar `y`, `M` on dates, and fractional widths, are refused.
- **`expand`, `patterns`:** not served.

## Core API

- **Alias `filter`, `routing`, `is_hidden`:** refused 501. A filter that any route forgot to apply would leak documents.
- **`profile: true`:** a named 400. Per-query timings stock reports cannot be measured here.
- **Wildcard index patterns on search:** refused. Use an alias.
- **`number_of_replicas` above 0:** accepted and ignored, and reads back as 0.
- **`_nodes/stats` `fs` and `transport`:** zeros by design.
