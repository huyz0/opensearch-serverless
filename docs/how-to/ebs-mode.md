# Run `ebs` indices

An `ebs` index keeps its acknowledged writes and its segments on node disks instead of the object store ([ADR 0900](../adr/0900-ebs-mode-with-pluggable-state-shard-copy-and-log-durability.md)). It is opt-in for each index: `hybrid`, where the object store keeps every write, is the default, and none of the settings below changes a `hybrid` index ([ebs-opt-in](../specs/ebs-opt-in/SPEC.md)). The doc site has the full guide: [Run EBS mode](../site/ebs/guide.md), with the [design](../site/ebs/design.md), [settings](../site/ebs/settings.md) and [failures and limits](../site/ebs/failures.md).

## Each node

Node-local values, read at start ([node settings](node-settings.md)):

- `serverless.node.local_copy_dir` (`OSS_LOCAL_COPY_DIR`): the directory that holds this node's copies and its quorum log replica. A node without one holds nothing and writes no quorum log.
- `serverless.node.local_copy_bytes` and `serverless.node.local_copy_max_extents` (`OSS_LOCAL_COPY_BYTES`, `OSS_LOCAL_COPY_MAX_EXTENTS`): how much that directory may hold.
- `node.attr.zone` (stock's key, in `opensearch.yml` or `-E`; the legacy `OSS_NODE_ATTR_ZONE` still works, deprecated): the node's zone. Copies and quorum log peers are spread across zones, so a fleet needs nodes in at least three.

## The cluster

Persisted cluster settings (`PUT /_cluster/settings`). The ones marked "read at start" take effect when a node next starts, so set them before the fleet starts:

| Setting | Value | Why |
|---|---|---|
| `cluster.routing.allocation.awareness.attributes` | `zone` | copies and peers are placed by zone |
| `serverless.copies.holder.enabled` | `true` | nodes keep copies of other nodes' commits (read at start) |
| `serverless.wal.node_log.quorum.replica.enabled` | `true` | each node keeps a quorum log replica for its peers (read at start) |
| `serverless.wal.node_log.quorum.enabled` | `true` | writers log `ebs` shards to the quorum log (read at start) |
| `serverless.storage.ebs.enabled` | `true` | a create may make an `ebs` index; refused unless every live node serves the mode ([ebs-accept](../specs/ebs-accept/SPEC.md)) |

`serverless.copies.min` (default 2, the least an `ebs` index takes) and `serverless.copies.min_zones` (default 2) set how many copies, in how many zones, a commit needs.

## The index

Create it with the mode, out of any shared bucket:

```json
PUT /orders
{"settings": {"index.serverless.storage.mode": "ebs", "index.serverless.bucket": "off"}}
```

The mode is set at create only. `index.serverless.copies.publish_gate` (`off`, `observe`, `enforce`; dynamic) overrides the cluster's `serverless.copies.publish_gate` for this index.

A `hybrid` index created with `"index.serverless.write_log": "quorum"` acknowledges on the quorum write log too, while the bucket keeps its segments ([hybrid-quorum-log](../specs/hybrid-quorum-log/SPEC.md)).

## Every index on node disks

The node setting `serverless.state.profile: ebs` puts index metadata, node leases, shard heads and commits on the state role ([ADR 0908](../adr/0908-ebs-metadata-and-membership-without-the-object-store.md)); every index is then `ebs` and `hybrid` is refused. The voters need addresses (`serverless.state.voters: 1=a@host:9300,...`, `serverless.state.enabled` on each voter), and each node needs a local copy directory. Copy confirmations and the quorum log settings above then default to true and the first start stores them, so nothing is written to the cluster settings beforehand; a value already there wins ([metadata-on-state](../specs/metadata-on-state/SPEC.md) AC-39, AC-55).

## Check it

- `GET /_cluster/health`: yellow while a shard waits for copies or a writer's quorum epoch has both peers in one zone, red when a commit has no copy anywhere ([ebs-health](../specs/ebs-health/SPEC.md)).
- `GET /_nodes/_local/stats/serverless_quorum_log`: the writer's and the replica's quorum log counts.
- `GET /_nodes/stats`, `serverless_cost`: state operations, cross-zone bytes and disk operations ([ebs-cost-meter](../specs/ebs-cost-meter/SPEC.md)).

The booted tests that start such a fleet, `crates/node/tests/ebs_rig/mod.rs` and `crates/node/tests/ebs_quorum_writer_boot.rs`, are a working example of every value above.
