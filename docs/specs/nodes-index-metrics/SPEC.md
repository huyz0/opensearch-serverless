# Nodes Stats index metric selection

OpenSearch 3.10.0 lets a client select index statistics on a Nodes Stats
route without collecting every section. In the serverless deployment,
the node already responds with the local scrape. The new selectors
use the same membership and local statistics.

## Acceptance criteria

- AC-1: Both stock path forms with `{metric}/{index_metric}` reach the Nodes
  Stats service and require `cluster:monitor/nodes/stats`. Existing paths
  accept the stock query forms with path values taking precedence. An explicit
  Nodes Info request for the node named `stats` keeps the Nodes Info action. Its explicit Nodes Stats path keeps the Nodes Stats action.
- AC-2: An indices submetric selects the matching sections in `indices`.
  Combined top-level metrics keep their own sections. Index and cache
  submetric names follow the stock flag tables. The index status and native-memory sections have the stock types.
- AC-3: Combining a submetric with all node metrics, using a submetric with
  a metric that has no submetrics, and supplying unknown names return stock
  400 exceptions. These checks run before sampling the node.
- AC-4: An empty selector chooses the local node. An unknown selector returns
  the empty stock node-count envelope. A scrape borrows the held membership
  and retains at most the local lease. It makes no object-store or peer calls.
- AC-5: An explicit empty index selection omits the indices section. Combining
  indices and caches with all submetrics includes the request-cache section.
  Configured plugins cannot claim these late-mounted core routes.

[Stock Nodes Stats route](https://github.com/opensearch-project/OpenSearch/blob/3.10.0/server/src/main/java/org/opensearch/rest/action/admin/cluster/RestNodesStatsAction.java)
[Stock index flags](https://github.com/opensearch-project/OpenSearch/blob/3.10.0/server/src/main/java/org/opensearch/action/admin/indices/stats/CommonStatsFlags.java)
[Existing local node statistics](../node-stats/SPEC.md)

## Local telemetry

Native memory reports the node's tracked memory reservations. An absent
shard request-cache store reports zero counters and the store name `none`.
The document and search status counter fields are zero until those
operation counters are tracked by the node.
