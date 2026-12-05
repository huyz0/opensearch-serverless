# Publish refreshed vectors when the tail engine cannot search them

The default refresh visibility can acknowledge via tail grants without a
published commit. The current overlay indexer refuses vectors. A cold reader
can therefore open checkpoint0 after refreshed writes through4 and return503,
even for match_all. This is separate from exact scoring or ANN effort.

## Acceptance criteria

- AC-1: a vector index containing several acknowledged refreshed writes is
  searchable through REST from a second coordinator by ordinary lexical and vector queries without
  priming a reader before those writes. Update/delete and a later publication
  preserve live documents and do not duplicate them. Nested/model vector
  mappings are included in the publication requirement.
- AC-2: a shard whose current mapping contains vectors publishes refreshes
  through the existing commit path instead of treating a tail-only grant as
  sufficient. Scalar/text mappings retain existing tail visibility behavior;
  no durability, refresh, tail or reader defaults change. The capability check
  borrows the bounded mapping tree and allocates no heap.
- AC-3: emulator operation counts distinguish the required vector publication
  from scalar tail-only refresh and assert every operation kind. Warm searches
  add zero store requests/bytes. No new timer, LIST, persistence format or
  per-index polling is introduced. Publication uses existing bounded batching.

This fixes normal refresh visibility; it does not add unpublished-vector search.
The newest-commit ask source/handler exist but are not wired into boot. No
booted opt-in capability is claimed here. Qualify cold remote normal-refresh
visibility separately from staged/unpublished writes and any restart limitation.
[ADR 0064](../../adr/0064-commits-are-staged-and-checkpointed.md),
[ADR 0004](../../adr/0004-bounded-memory-and-streaming.md) and
[ADR 0035](../../adr/0035-the-tail-overlay-is-on-by-default.md) apply.
