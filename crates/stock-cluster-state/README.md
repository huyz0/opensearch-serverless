# oss-stock-cluster-state

Stock OpenSearch's `ClusterState` as data, and its Java wire codec at 3.10.0: the full form a cluster manager sends on join and publication, and the diff form it publishes after ([ADR 0218](../../docs/adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md), [spec](../../docs/specs/stock-cluster-state-codec/SPEC.md)). Sans-IO; built only into a node with the `stock` feature.

## Owns
The model (`ClusterState`, `Metadata`, `IndexMetadata`, templates, aliases, `CoordinationMetadata`, `RoutingTable`, `ShardRouting`, `UnassignedInfo`, `RecoverySource`, `DiscoveryNodes`, `ClusterBlocks`), their readers and writers in full and diff form, applying a diff, the generic-value and settings encodings, and the custom registry (`Custom`, `CustomDiff`, `CustomCodec`, `CustomRegistry`) through which `Metadata.Custom` and `ClusterState.Custom` values are decoded. The customs themselves live in `src/customs/`.

## Depends on
`oss-transport` for `Input`, `Output`, `WireVersion`, `DiscoveryNode`, `TransportAddress` and `RemoteException`. Nothing else in the workspace.

## Entry points
- `WireCtx::new(version, &registry)`: the version (only `WireVersion::SHELL`) and the customs to decode with; `customs::registry()` is the one the node uses.
- `CustomRegistry::register(scope, codec)` for each custom a codec decodes; `read_named` for a custom in full form, `read_keyed` for one inside a diff.
- `ClusterState::from_bytes` / `read` / `write`, and `ClusterStateDiff::from_bytes` / `read` / `write` / `apply` (refused unless the diff was made from the state it is applied to).

## Limits
- An unassigned shard's failure is kept as its bytes, measured by `oss-transport`'s exception reader. It reads the 3.10.0 exception types with no fields of their own and those whose fields shard, recovery and transport failures carry; a failure whose exception, or a cause in its chain, carries fields that reader does not know (a search phase failure, a cluster block, a script error) cannot be measured, so the state holding it is refused (`StateError::Unsupported`) until the reader learns that exception.
- Read then written, a state or diff is byte-identical to Java's. A state made by applying a diff is equal to Java's but may write its maps in another order: Java iterates its hash maps in hash order, this crate keeps upserts last.
- Generic values nest at most `MAX_DEPTH` (100) deep; Java allows 1,000.
- Fixtures: `tests/fixtures/README.md` says how they were recorded from a stock node.
