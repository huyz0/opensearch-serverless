# Describe cluster setting definitions

OpenSearch 3.10.0 uses `GET /_cluster/settings/_describe` to read declared
defaults and validation. This route describes definitions from the Rust
node's registered settings and loaded plugin declarations.

## Acceptance criteria

- AC-1: Exact names and dotted prefixes ending in `.*` select matching
  definitions. Duplicate selectors produce one entry per name. The result
  is keyed by setting name in ascending order. Only canonical concrete
  setting names appear, including when a loaded plugin has declared
  other keys.
- AC-2: A missing selector, blank entries, invalid names and invalid
  wildcards produce the stock validation error. Unknown names contribute
  no results. The response reports `dynamic`, the nonempty declared
  default, numeric bounds and type when known, and the description.
- AC-3: The route requires `cluster:monitor/settings/describe`. It reads
  declared metadata, performs no store or peer operations, and reserves
  selector and response bookkeeping before allocation. Generic JSON
  response filtering remains available.

[Stock route](https://github.com/opensearch-project/OpenSearch/blob/3.10.0/server/src/main/java/org/opensearch/rest/action/admin/cluster/RestClusterDescribeSettingsAction.java)
[Route authorization](../../adr/0051-authorization-at-the-route-by-action-table.md)
