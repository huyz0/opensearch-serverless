# Literal alias selectors in alias existence checks

An existing alias can select its concrete indices on the index-scoped alias HEAD routes. These HEAD answers do not enumerate alias metadata for the response body.

## Acceptance criteria

- AC-1: A literal alias in the index position returns 200 for an unnamed HEAD if any member index exists. Named HEAD returns 200 when the requested alias covers at least one live selected index and 404 otherwise.
- AC-2: The successful HEAD response sends no body and requires no representation-length calculation. Authorization uses the existing alias rule.
- AC-3: The selector costs one derived-register GET. A different named alias costs at most one further GET. The route verifies live member descriptors as needed and performs no writes or LISTs, with at most 64 member probes.

The GET listing shape, data stream selectors and expression selectors are separate compatibility work. [Stock alias action](https://github.com/opensearch-project/OpenSearch/blob/3.10.0/server/src/main/java/org/opensearch/rest/action/admin/indices/RestGetAliasesAction.java) and [ADR 0006](../../adr/0006-http-stack.md).
