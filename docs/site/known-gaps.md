# Known gaps

What a stock OpenSearch client may send that this system refuses or answers differently, and why it is left. Each is a named refusal, not a silent difference. The full per-route detail is in [OpenSearch compatibility](../compatibility.md). A gap is left when closing it would not scale to millions of indices and thousands of nodes, would give a wrong answer, or has too little use to pay for its cost.

## Indices on node disks (`ebs`)

- **Restore into an `ebs` index, CCR follow of an `ebs` leader, `_clone`, `_split` and `_shrink`:** refused. A snapshot of an `ebs` index restores into a `hybrid` one. [Failures and limits](ebs/failures.md) lists the rest.
- **`index.number_of_replicas`:** not read for copies; an `ebs` index's copies are `index.serverless.copies.min`.
- **`index.remote_store.enabled`:** refused; the storage mode is `index.serverless.storage.mode`.

## Index state management

- **`close`, `open`:** served as `index.blocks.read` and `index.blocks.write`, not as stock's close: the answer is 403 `cluster_block_exception` instead of `index_closed_exception`, `_cat/indices` still shows the index open, and nothing is freed. A reader stops answering within `serverless.search.read_block_recheck_millis` (30 s by default); a node of the earlier shell keeps serving a shard it holds open until it opens it again. `POST /{index}/_close` and `_open` are not served.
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
- **`_nodes/stats` `fs.io_stats` and `transport`:** measured on the node, with two differences from stock. `fs.io_stats.devices` is present only where the kernel names the block device behind the store or page-cache directory in `/proc/diskstats`; on an overlay file system it is absent and the totals are zero, while the capacity figures are always real. `transport` counts this node's own frames (handshakes included, pings not), not an HTTP connection or a forwarded byte count.
