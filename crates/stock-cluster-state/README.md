# oss-stock-cluster-state

Stock OpenSearch's `ClusterState` as data, and its Java wire codec at 3.10.0: the full form a cluster manager sends on join and publication, and the diff form it publishes after ([ADR 0218](../../docs/adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md), [spec](../../docs/specs/stock-cluster-state-codec/SPEC.md)). Sans-IO; built only into a node with the `stock` feature.

## Owns
The model (to come in the codec change: `ClusterState`, `Metadata`, `IndexMetadata`, templates, aliases, `CoordinationMetadata`, `RoutingTable`, `ShardRouting`, `UnassignedInfo`, `RecoverySource`, `DiscoveryNodes`, `ClusterBlocks`), their readers and writers in full and diff form, applying a diff, the generic-value and settings encodings, and the custom registry (`Custom`, `CustomDiff`, `CustomCodec`, `CustomRegistry`) through which `Metadata.Custom` and `ClusterState.Custom` values are decoded. The customs themselves live in `src/customs/`.

## Depends on
`oss-transport` for `Input`, `Output`, `WireVersion`, `DiscoveryNode`, `TransportAddress` and `RemoteException`. Nothing else in the workspace.

## Entry points
- `WireCtx::new(version, &registry)`: the version (only `WireVersion::SHELL`) and the customs to decode with; `customs::registry()` is the one the node uses.
- `CustomRegistry::register(scope, codec)` for each custom a codec decodes; `read_named` for a custom in full form, `read_keyed` for one inside a diff.
- To come: `ClusterState::read` / `write`, `ClusterStateDiff::read`, `write`, `apply`.
