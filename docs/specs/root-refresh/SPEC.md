# Deployment-wide refresh selectors

OpenSearch 3.10.0 serves refresh through both `GET /_refresh` and
`POST /_refresh`. A caller can refresh the default deployment scope or
pass an `index` selector. Each selected serverless shard is refreshed by
the writer that owns it.

## Acceptance criteria

- AC-1: Both root methods use the existing shard refresh operation.
  They return `_shards.total`, `successful` and `failed`. A document
  written with automatic refresh disabled becomes searchable after a
  successful explicit refresh. Unavailable owners contribute to the total
  and operation failures also contribute to the failed count and grouped
  diagnostics. A genuine operation failure produces an error HTTP status.
- AC-2: Literal names, aliases and data stream names use derived keys.
  Wildcard selections use one bounded raw page. Alias and data stream
  backing indices are resolved before refresh and each shard is refreshed
  once.
- AC-3: `ignore_unavailable`, `allow_no_indices`, `expand_wildcards`
  and `ignore_throttled` use stock parsing and missing-selection errors.
  Invalid options and names are handled before calling a shard owner.
- AC-4: A truncated raw descriptor page returns 429 before descriptor
  reads. A refresh plan admits at most 256 concrete indices and 1,024
  shard refreshes. A failure to admit a plan sends no shard calls.
- AC-5: The root selection uses the deployment administration boundary
  in ADR 0051. Existing named refresh remains available with its
  index permission. Local and remote refreshes follow the normal
  publication path and introduce no periodic work.

[OpenSearch refresh route](https://github.com/opensearch-project/OpenSearch/blob/3.10.0/server/src/main/java/org/opensearch/rest/action/admin/indices/RestRefreshAction.java)
[Route authorization](../../adr/0051-authorization-at-the-route-by-action-table.md)

## Request cost

A wildcard selection uses one LIST over at most 256 raw keys. The resolver
GETs each key at most once. The raw catalog, up to 64 explicit terms and up
to 256 selected backing names bound those reads. Each admitted shard then
runs the existing writer refresh, including publication when necessary.
Independent descriptor reads and shard dispatch use bounded parallel workers.
Alias members missing from the first descriptor round share a second round.
