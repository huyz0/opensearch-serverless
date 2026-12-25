# Stock placement: stock shards stay off Rust nodes (M2-A)

## Serves

Milestone M2 of [ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md): decision D6 (keep stock shards off Rust nodes until M4), then a Rust member that announces the `data` role and the storage attributes, so `hybrid` and `ebs` indices can be placed on it.

## Decision (D6, recorded in ADR 0218)

The cluster's awareness list names `shard_indexing_pressure_enabled`, a node attribute every Java 3.10.0 node carries (`Node.java` forces it after the operator's settings) and a Rust node never announces. `AwarenessAllocationDecider` then answers NO on a Rust node for every shard of every index, except an index set to `auto_expand_replicas: *-all`, which awareness ignores. `hybrid` and `ebs` indices are `0-all` and carry `index.routing.allocation.require.oss_storage_<mode>: true`, so they go only to Rust nodes; stock `*-all` indices (the security plugin's config index) carry `index.routing.allocation.exclude.oss_storage_<mode>: true`. The setting is persistent cluster state: every manager applies it, including after a failover, and it is applied inside the manager's own join, create and rebalance reroutes, so nothing races it. No Java change, no plugin, no restart; M4 removes it by restoring the old awareness list.

## Change

**Slice 1 (AC-1 to AC-7).**
- Two node-local boot values (`names.tsv`): `serverless.node.stock_storage` (`OSS_NODE_STOCK_STORAGE`), the storage modes the member serves, a comma list of `hybrid` and `ebs`, empty by default; `serverless.node.attributes` (`OSS_NODE_ATTRIBUTES`), the node's own attributes as `key:value` pairs (the cluster's awareness attributes, such as its zone), as stock's `node.attr.*`.
- With no mode the member announces no role and no attribute, as in M1. With modes it announces the `data` role, `oss_storage_<mode>: true` for each, and its attributes. An attribute named `shard_indexing_pressure_enabled` or `oss_storage_*` is refused at start.
- Join validation, for a member that serves a mode, refuses with a named reason and the fix command when the state's awareness list (transient over persistent) lacks `shard_indexing_pressure_enabled`, when an attribute the member announces is in the awareness list with a value no other data node has (an extra awareness value lowers the per-value ceiling of stock copies), or when an unmarked index set to `*-all` does not exclude every mode the member serves. The same check runs on each committed state: a change after the join (the operator resets the awareness list) logs `stock placement unguarded` with the reason, once, and `stock placement guarded again` when fixed. Leaving the cluster or failing copies is slice 2's.
- The install step is one command: `scripts/stock-placement/install.py --url <http>` appends the attribute to the awareness list (keeping the cluster's own entries, those of `opensearch.yml` included, persistent) and adds the excludes to every unmarked `*-all` index; `--remove` undoes both (M4) and refuses while a Rust data node is in the cluster. It changes nothing when run twice. It takes basic authentication or a client certificate (the security plugin's admin certificate is the only one that may change the settings of its config index), refuses with the security plugin installed when that index is not visible, and names the indices with a metadata write block, changing nothing.

**Slice 2 (AC-8 to AC-9), after M2-C answers shard failures.** A stock `*-all` index created after the join, without the exclude: the member asks the manager to add it (`indices:admin/settings/update`), then fails any stock copy assigned to it with a named reason; when the update is refused it fails the copy and logs the fix command.

Owed to M2-C: a data node receives the manager's shard-store fetches (`internal:gateway/local/started_shards[n]`, `internal:cluster/nodes/indices/shard/store[n]`) when an existing stock primary is allocated after a restart; until the member answers them with "no copy", each such allocation sees a failed fetch from it. An operator's `allocate_empty_primary` or `allocate_stale_primary` command ignores deciders and can still put a stock primary on it.

Not changed: a `serverless` node, and a stock member with no mode (no role, no attribute, the same join validation).

## Acceptance criteria

- AC-1: with no `serverless.node.stock_storage`, the member describes itself with no role and no attribute.
- AC-2: with `hybrid,ebs` and `zone:a`, it announces the `data` role and the attributes `zone=a`, `oss_storage_hybrid=true`, `oss_storage_ebs=true`; an unknown mode, a pair without `:`, and an attribute named `shard_indexing_pressure_enabled` or `oss_storage_x` are refused at start, each by name.
- AC-3: join validation of a member serving a mode refuses a state whose awareness list lacks the attribute, naming the attribute and the command; accepts it in the persistent list, in the transient list, as a list value and as a comma string; a transient list without it overrides a persistent one with it.
- AC-4a: join validation refuses an announced awareness attribute whose value no other data node has, naming it, and accepts it when a Java data node has the value or the attribute is not in the list; a committed state without the attribute in the awareness list is noted with the reason.
- AC-4: join validation refuses a state with an unmarked `0-all` index lacking the exclude for a served mode, naming the index; accepts it with the exclude, and accepts a marked `0-all` index without one; a member serving no mode validates every such state.
- AC-5: `install.py` run twice against the rig gives the same settings as run once; it keeps an existing awareness entry; `--remove` restores the list it found.
- AC-6: in the rig (3 Java 3.10.0 nodes, every bundled plugin), after `install.py`, a Rust member with `hybrid` joins with the `data` role and attribute; no shard of a stock index (6 shards x 1 replica created before it joined, one created after) is ever on it, across a manager failover; cluster health is green throughout except while the failover reassigns; an index created with `auto_expand_replicas: 0-all` and the require marker is assigned to it (the shard may stay initializing: shard lifecycle is M2-C).
- AC-7: without `install.py`, the member serving `hybrid` is refused at join with the attribute named, and leaves no shard in the cluster.
- AC-8 (slice 2): a stock `0-all` index created after the join ends with the exclude and no copy on the member, and green.
- AC-9 (slice 2): a refused update leaves a named log line with the fix command.
