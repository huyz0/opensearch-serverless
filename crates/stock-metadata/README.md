# oss-stock-metadata

Stock OpenSearch's metadata services as pure executors, so a Rust cluster manager in a stock cluster changes index metadata the way a Java one would ([ADR 0227](../../docs/adr/0227-a-rust-node-leads-a-stock-cluster-with-no-java-manager.md), [spec](../../docs/specs/stock-metadata/SPEC.md)). Each executor takes the committed `ClusterState` and a request and answers the state Java's service builds before its reroute, or the exception Java throws, with its class, message and cause. The leader runs the reroute after it.

## Owns
Delete index (`delete`): `MetadataDeleteIndexService.deleteIndices` at 3.10.0: the indices in Java's `HashSet` order, the uuid check, data stream backing indices (the write index refused), the snapshot in progress check, routing, blocks and metadata removed, tombstones added to the index graveyard and the oldest purged past its cap, restores of a deleted index failed. Java's exceptions (`error`) and `String.hashCode`/`HashMap` bucket order (`java_hash`).

## Depends on
`oss-stock-cluster-state` for the state model and its customs. Nothing depends on it yet; the stock leader's host will.

## Entry points
`delete_indices(state, indices, now_ms, max_tombstones)` answers the new state or a `Failure`. `MAX_TOMBSTONES` is Java's default graveyard cap (`cluster.indices.tombstones.size`, a node setting). Tests: `tests/recorded.rs` replays every recorded case; unit tests beside each module.

## Limits
- The caller resolves names, checks blocks and `action.destructive_requires_name` before the executor, as Java's transport action does.
- A state that already lost an index's metadata but kept its routing is not repaired; Java does not repair it either.
- Memory is linear in the state; the executor clones the parts it changes.
