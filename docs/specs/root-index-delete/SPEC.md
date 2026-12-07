# Delete an index by query parameter

The stock root DELETE route accepts an explicit literal index in the query. The same index mutation serves the root and named paths.

## Acceptance criteria

- AC-1: DELETE at the root with a concrete index removes that index and sends the stock acknowledgement. Ignoring a missing concrete index returns the same acknowledgement. Both spellings use equal metered operations.
- AC-2: Omitted and empty index parameters return the stock validation error before any object-store operation.
- AC-3: The root form requires all access under [ADR 0051](../../adr/0051-authorization-at-the-route-by-action-table.md). The named form retains its index authorization.
- AC-4: Both paths validate timeout syntax, timeout aliases and index option values before any storage operation. Explicitly ignored missing names retain the stock acknowledgement.

[Stock RestDeleteIndexAction](https://github.com/opensearch-project/OpenSearch/blob/3.10.0/server/src/main/java/org/opensearch/rest/action/admin/indices/RestDeleteIndexAction.java).
