# Scoped parent-child joins

A shard can hold many groups whose parent IDs share a group prefix. A join for one group can build a smaller ordinal map by seeking directly to that range in each segment. See [OpenSearch #23229](https://github.com/opensearch-project/OpenSearch/issues/23229) and [ADR 0911](../../adr/0911-scoped-joins.md).

## Acceptance criteria

- AC-1: Only `scoped_has_child` and `scoped_has_parent` accept `scope_prefix`. Require one nonempty string.
- AC-2: Match the bytes of the shared parent ID on both sides across refreshes. Children can have unrelated IDs.
- AC-3: Preserve [join options](../join-queries/SPEC.md), including score and count limits. Reject inner hits as ordinary joins do.
- AC-4: Resolve scoped queries without building full reader ordinals. Keep ordinary query behavior unchanged.
