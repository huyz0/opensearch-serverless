# Remote transport information

`GET /_remote/info` describes registered transport connections for cross-cluster search. The serverless replication catalog points to object stores. [The replication spec](../replication/SPEC.md) defines those settings.

## Acceptance criteria

- AC-1: GET returns the stock empty JSON object. Registering an object-store replication source does not add transport connections to this response.
- AC-2: An unknown query parameter returns the stock 400 error. The route performs zero object-store operations.
- AC-3: When security is enabled the route uses the stock remote-info cluster action under [ADR 0051](../../adr/0051-authorization-at-the-route-by-action-table.md).

Stock source [RestRemoteClusterInfoAction](https://github.com/opensearch-project/OpenSearch/blob/3.10.0/server/src/main/java/org/opensearch/rest/action/admin/cluster/RestRemoteClusterInfoAction.java).
