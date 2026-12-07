# Identifiers for alias writes

OpenSearch 3.10.0 permits the alias and index to come from the path, query parameters or request body. The same literal-name mutation serves the supported PUT and POST spellings. [ADR 0051](../../adr/0051-authorization-at-the-route-by-action-table.md) defines the route permissions.

## Acceptance criteria

- AC-1: The stock named and unnamed PUT and POST spellings accept literal index and alias identifiers. If names come from more than one source, the body overrides path defaults, and path parameters override query defaults. A successful request sends the stock acknowledgement.
- AC-2: A missing index, a missing alias and an unknown body field receive their stock 400 responses before any object-store request.
- AC-3: The alternate spellings have the same authorization and object-store operations as the original route.

The existing mutation still serves concrete, literal names and the write-index flag. Alias filters, routing, wildcard and multi-index requests require separate compatibility work.
