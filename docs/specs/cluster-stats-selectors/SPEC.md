# Cluster statistics selectors

OpenSearch 3.10.0 accepts node, node metric, and index metric selectors
on cluster statistics. The serverless endpoint projects its existing
statistics and held membership to the requested response sections.

## Acceptance criteria

- AC-1: Register the two metric-qualified routes. Path selectors take
  precedence over the equivalent query parameters and all four routes
  require `cluster:monitor/stats`.
- AC-2: Deduplicate selectors and validate `_all`, node metrics and index
  metrics using stock names and error envelopes. Validate `timeout` even
  when the local snapshot can answer immediately. Node selectors use exact
  IDs, names, published hosts, zone attributes and ordered role selectors.
- AC-3: Selected nodes determine the node counts, versions and available
  local measurements. The response includes `nodes` and `indices` only
  when requested and includes only the selected metric sections. A
  request for a missing node returns an empty selection. A scoped response
  omits status when its selected leases have no cluster-manager role.
- AC-4: The route reads the held member snapshot without loading object
  storage. Selector, escaped cluster name, reply and local sampling
  allocations use the request budget.

The cluster has no elected manager. The default fleet summary retains its
serverless status, and named subsets use lease roles as the indicator.
Cluster-wide index telemetry and remote process and host samples require
separate measurement sources.

[Stock action](https://github.com/opensearch-project/OpenSearch/blob/3.10.0/server/src/main/java/org/opensearch/rest/action/admin/cluster/RestClusterStatsAction.java)
[Route authorization](../../adr/0051-authorization-at-the-route-by-action-table.md)
