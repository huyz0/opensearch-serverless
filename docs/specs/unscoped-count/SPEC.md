# Count across the deployment

The coordinator serves the stock root Count and CAT Count paths using the same query parsing and shard aggregation as an index-scoped request. Reads use the deployment descriptor namespace. [ADR 0051](../../adr/0051-authorization-at-the-route-by-action-table.md) governs access to deployment-wide names.

## Acceptance criteria

- AC-1: GET and POST `/_count` and GET `/_cat/count` return the total over the visible open indices. Explicit `index` query parameters can scope either route without discovery. A visible data stream includes its backing indices once.
- AC-2: The root Count route honors the default open wildcard expansion, explicit hidden inclusion and an empty expansion. It returns the stock no-indices result or the stock `allow_no_indices=false` error. With a positive cutoff and no selected shards it includes `terminated_early: null`.
- AC-3: A non-administrator cannot enumerate deployment targets through these root routes. The search still checks its wildcard read scope.
- AC-4: Discovery uses one raw listing and checks at most 256 descriptor keys. It refuses a truncated listing before reading any descriptor. Tombstone-heavy catalogs share the same strict limit. The existing search limit applies to concrete indices. Named counts and empty expansions do no LISTs. CAT Count help and refused boolean parameters do no storage operations. Independent catalog GETs use bounded parallel readers with size hints from the same listing. The request merges results in descriptor-key order and stops before dispatching another batch after a terminal error. The catalog accepts the configured register size used by the index and alias writers.

These routes require a coordinator with the deployment catalog. Requests beyond the configured query fan-out receive an explicit error.
