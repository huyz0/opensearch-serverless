# Stock metadata services

Stock OpenSearch 3.10.0's metadata services in `oss-stock-metadata`, as pure executors a Rust leader calls ([ADR 0227](../../adr/0227-a-rust-node-leads-a-stock-cluster-with-no-java-manager.md), decision in the options brief `stock-mode/m5-admin-writes-options.md` of the project files): given the committed cluster state and a request, the state Java's service builds before its reroute, or the exception Java throws. Delete index comes first; the leader's acknowledgements and the node's handler for `indices:admin/delete` are later changes.

## Scope

- **Delete index** (`MetadataDeleteIndexService.deleteIndices`, as the delete index action runs it): the indices in Java's `HashSet` order (which decides the tombstones' order; a ninth index in one bucket of a small table doubles it, as `treeifyBin` does); a missing index refused as `IndexNotFoundException` naming its name and uuid, one whose uuid differs from the state's with Java's `IllegalStateException` cause as well; a data stream's write index refused, its other backing indices removed from the stream; an index in a snapshot in progress (not a partial one) refused with `SnapshotInProgressException`, naming the indices in Java's order; routing, blocks and index metadata removed; one tombstone per index appended to the index graveyard (made when absent) and the oldest purged past the cap; the shards of a restore in progress of a deleted index failed with "index was deleted" and the restore's state recomputed.
- **Outside the executor:** name resolution, blocks and `action.destructive_requires_name` (the transport action's), the reroute (the leader's), acknowledgements and the clock.

## Acceptance criteria

- AC-1: every case Java recorded in `crates/stock-metadata/tests/fixtures/delete.txt` replays through `delete_indices`: the state after equal by value to Java's (map order aside, which followers do not depend on), or Java's exception class, message, cause and index. The recordings cover one to 21 indices, repeats, nine in one bucket, the graveyard cap (purged, zero kept, onto existing tombstones), a stale uuid, a missing index, two refusals in either order, data stream backing and write indices and two backing indices of one stream, a snapshot in progress and a partial one, two snapshots and an unknown uuid, restores failed and pending.
- AC-2: tombstones follow Java's set order, not the request's; a graveyard is made when there is none and kept to its cap; a restore not touching a deleted index is left as it was; the restore state is recomputed as Java computes it.
- AC-3: crate coverage at or above 95% of lines; module size, layering, port-map and crate-layout checks pass.
