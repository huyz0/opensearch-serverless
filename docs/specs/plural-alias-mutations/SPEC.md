# Index-scoped plural alias mutations

OpenSearch 3.10.0 registers `PUT|POST|DELETE /{index}/_aliases/{name}` in the same handlers as the singular `_alias` paths. The plural paths use the existing bounded literal-index, literal-alias mutation contract and route authorization. [ADR 0051](../../adr/0051-authorization-at-the-route-by-action-table.md) defines the authorization policy.

## Acceptance criteria

- AC-1: PUT and POST to the plural path add the named alias with the same body and acknowledgement as the singular path. DELETE removes it and returns the same acknowledgement.
- AC-2: The plural and singular spellings cost the same metered object-store operations for each mutation, with zero LISTs.
- AC-3: The plural paths require `all_access` when security is enabled, like the singular paths.

Other route spellings and alias options have their own compatibility requirements.
