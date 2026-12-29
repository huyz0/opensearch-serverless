# Stock shards on a Rust node: a replica takes its primary's writes

## Serves

[ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md), milestone M4 (a Rust data node holds stock index shards), slice S5b of the M4 plan, its second part: a stock replica held on a Rust member ([stock-replica-recovery](../stock-replica-recovery/SPEC.md)) takes its primary's writes, refreshes and flushes, so an index with a replica on a Rust member keeps that copy through writes instead of failing it.

## Change

- `crates/node/src/stock/stock_shards/replica_permit.rs`: the replica operation permit (`IndexShard.acquireReplicaOperationPermit` at 3.10.0) every replica phase takes, moved out of the syncs: another allocation id or no copy held is a shard not held, as Java answers it (a primary ignores it on a refresh or flush and fails the copy on a bulk or resync, as `WriteActionReplicasProxy` does); an older primary term is refused as too old; a newer one is refused, as this member does not follow a promoted primary yet; the request's global checkpoint is taken unless it is past the copy's persisted local checkpoint. Each phase answers the copy's persisted local and synced global checkpoints.
- `crates/node/src/stock/stock_shards/replica_writes.rs`:
  - `indices:data/write/bulk[s][r]` (`TransportShardBulkAction.performOnReplica`): each item is applied at the primary's sequence number, term and version, a delete with its routing; an item the primary failed after giving it a sequence number is a no-op at that number (at the copy's term when the failure names none), one it failed before that or answered as a no-op is skipped; an update item, a non-JSON source or an item with no primary result is refused, failing the copy. The translog is synced before the answer, and any refresh policy but none refreshes an open copy (`wait_for` answered as an immediate refresh). A copy still recovering applies the operations, as the primary sends them once it tracks the copy.
  - `indices:admin/refresh[s][r]` and `indices:admin/flush[s][r]` refresh or flush an open copy; a recovering copy leaves both to its recovery (a flush syncs its translog).
  - `internal:index/seq_no/resync[r]` is refused after the permit, by name: a resync comes from a promoted primary, which this member does not follow yet (S5d).
- The bulk replica phase replaces the shard actions' refusal on a member holding stock shards (`add_with_shard_actions` keeps that order); a member holding none keeps the refusal and adds none of these.
- `crates/node/src/stock/shard_actions/lanes.rs`: the write, refresh and flush replica phases run on a transport lane of their own (32 threads, 10,000 waiting, each frame held in the transport budget), apart from the shared workers carrying publications and follower checks and from the primary hops, since a rejected replica phase fails the copy, which is why Java force-executes them.

Not in this slice: following a promoted primary (a newer term, the resync, rolling the copy back to the global checkpoint), `max_seq_no_of_updates_or_deletes` (not taken: it only lets Java skip a version lookup), a mapping update the copy waits for (the copy maps an operation's new field itself), a refresh that waits for a scheduled one (`wait_for` refreshes at once), the per-index translog durability (`async` is synced on every request), the no-op's reason written as the failure's message alone (Java writes the exception's class before it), a flush holding the copy's lock through its commit (the copy's replica bulks wait for it), and a rig run of a Java primary with a Rust replica, which comes with S5c's primary side.

## Acceptance criteria

- AC-1: A bulk replica phase on an open copy applies an index and a delete at the primary's sequence numbers and versions, a routed delete with its routing in the translog, a failed item with a sequence number as a no-op (at the copy's term when it names none), skips a failure without one and an update no-op, refreshes, and answers a local checkpoint with no gap and the primary's global checkpoint.
- AC-2: The same bulk replica phase sent again changes nothing and gets the same answer.
- AC-3: A bulk, refresh and flush replica phase sent to a copy still recovering, once the primary tracks it, are answered; the bulk's writes are in the copy once it opens, beside every operation of its recovery, and a newer write of a document the recovery then replays at an older number stays.
- AC-4: A refresh and a flush replica phase on an open copy are answered, and after the flush the copy's files open with no operation to replay.
- AC-5: A replica phase naming another allocation id, or a shard not held, is a shard not found; an older term is refused as too old (a newer term and a resync are followed since [stock-replica-follow](../stock-replica-follow/SPEC.md)); a source in a media type this member does not parse is an illegal state; nothing refused is applied.
- AC-6: On a member holding stock shards the stock replica answers the bulk replica phase in place of the shard actions' refusal; and the replica phases run on a lane apart from the shared workers, the write hops and the broadcast hops.
