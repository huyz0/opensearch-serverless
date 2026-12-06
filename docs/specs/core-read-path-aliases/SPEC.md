# Stock read path aliases

OpenSearch 3.10.0 registers two spellings for a named index settings read and two spellings for a node info read scoped to a node and metrics. Register the additional spellings against the existing Rust handlers.

## Acceptance criteria

- AC-1: `GET /{index}/_setting/{name}` serves the same named settings view as `GET /{index}/_settings/{name}`, including query options, status, and response body.
- AC-2: `GET /_nodes/{node_id}/info/{metric}` serves the same view as `GET /_nodes/{node_id}/{metric}` for the same node and recognized metric selection. The explicit path ignores unknown metrics as stock does.
- AC-3: The alternate spellings use the same authorization and object-store request budgets as the existing routes. The named settings read costs one descriptor GET per requested concrete index within the existing request limit. Nodes info continues to use the in-memory lease view.

- AC-4: The explicit info path always returns node info. It treats `stats` as a node selector or an unknown info metric according to its segment. The dedicated stats paths keep their existing responses and require the node-stats action.

## Test plan

Exercise both spellings of each read through HTTP with a settings name filter or node and metric selector. Check the authorization table and use metered emulator fixtures for the request budgets.

## Java references

[Get settings](https://github.com/opensearch-project/OpenSearch/blob/3.10.0/server/src/main/java/org/opensearch/rest/action/admin/indices/RestGetSettingsAction.java) and [nodes info](https://github.com/opensearch-project/OpenSearch/blob/3.10.0/server/src/main/java/org/opensearch/rest/action/admin/cluster/RestNodesInfoAction.java).
