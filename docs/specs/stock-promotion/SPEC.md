# Stock shards on a Rust node: a replica promoted to primary

## Serves

[ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md), milestone M4 (a Rust data node holds stock index shards), slice S5d of the M4 plan, its first part. When the manager promotes a stock replica held on a Rust member, for example because the primary's node left, the Rust copy becomes the primary, as Java's `IndexShard.updateShardState` makes a replica primary at 3.10.0. Before this, the promotion was failed by name, so the shard lost that copy too.

## Change

- `crates/stock-engine/src/engine/recovering.rs`: `LocalShard::fill_seq_no_gaps(term)` fills every sequence number above the processed checkpoint up to the max with a no-op at the new term, then syncs the translog (`InternalEngine.fillSeqNoGaps`).
- `crates/node/src/stock/stock_shards/promotion.rs`: the promotion, under the copy's lock:
  1. The engine takes the new term, which rolls its translog.
  2. The gaps are filled.
  3. The operations above the last known global checkpoint are snapshotted from the translog.
  4. The copy leads its replication group from the applied state (`activatePrimaryMode` at its local checkpoint).
- **The primary-replica resync** (`PrimaryReplicaSyncer`): every operation above the global checkpoint goes to each copy the group tracks as `internal:index/seq_no/resync[r]`.
  - Batches hold up to about 512 KiB, and at least one operation.
  - The first batch's `trim_above_seq_no` is the global checkpoint, and later batches carry none. One batch is sent even when there is nothing to resync.
  - Each batch is wrapped with the primary's term, global checkpoint and max sequence number, as a write's replica phase is.
  - In-sync copies the routing no longer assigns are marked stale first. A copy that fails a batch is reported to the manager and not marked stale, as Java's `ResyncActionReplicasProxy` keeps it in sync for a cluster restart.
  - A resync that cannot go on while the copy still leads (a translog read failing, a batch not written, a report the manager does not take) fails the primary with the manager, as Java's `failShard("exception during primary-replica resync")` does.
  - The resync stops once the primary is closed or no longer leads at the promotion's term.
  - The member's engine queues resyncs to four threads of its own, in the order of the promotions (the caller's thread when none can be started), so the data plane goes on settling states and writes go on at numbers above it.
- **Repeats and refusals.** A promotion of a copy that already leads its group does nothing. A promotion of a copy that is not held here, of another copy of the shard, or of a copy still recovering is refused.
- `crates/node/src/stock/stock_shards/split.rs`: the member's engine promotes a stock copy through the above, and a hybrid or ebs copy as before.

Not in this slice:
- **Following a primary promoted elsewhere** (a Rust replica taking a newer term, rolling back to the global checkpoint, and applying a resync), which part 2 brings. Until then such a copy is failed by its new primary and recovers again.
- **Restoring a reset history from the translog** before the term is taken (`restoreLocalHistoryFromTranslog`). A Rust replica is never reset, so there is nothing to restore.
- **Resync handling Java has and this lacks:**
  - a resync timeout (`indices.recovery.primary_resync_timeout`);
  - the engine refusing writes once its resync failed (it waits for the manager to remove the copy);
  - the highest auto-id timestamp seen (the max unsafe one is sent).
- **Peer recovery retention leases.**
- **A relocation's hand-off.**
- **A rig run where the resync reaches a Java replica.** The manager picks which replica to promote, and with two candidates it picked the Java one.

## Acceptance criteria

- AC-1: A Rust replica holding operations 0, 1 and 3 of term 1, its global checkpoint at 0, promoted at term 2 takes term 2, fills sequence number 2 with a no-op of term 2, and its local checkpoint is 3.
- AC-2: It sends the started, in-sync replica on another node resync batches that name that copy, carry term 2, and together hold operations 1, 2 (the no-op) and 3; the first trims above 0 and later ones trim nothing.
- AC-3: The copy answering at 3 moves the new primary's global checkpoint to 3. A second promotion of the same copy sends nothing.
- AC-4: A copy failing the resync is reported to the manager at term 2, naming the resync, not marked stale.
- AC-5: A promotion naming another copy of the shard, or a shard not held, is refused.
- AC-8: A resync whose failed copy the manager does not take stops, and fails the primary with the manager, not marked stale.
- AC-9: A copy with nothing above its global checkpoint still sends one batch, with no operations, trimming above it.
- AC-10: The member's engine runs the resync on a thread of its own and returns before it finishes.
- AC-6: `LocalShard::fill_seq_no_gaps` fills exactly the missing numbers with no-ops of the new term, and fills nothing a second time.
- AC-7: On the stock rig, a Java primary with a Rust replica has its copy cancelled. The Rust replica is promoted and takes more writes, and the Java copy assigned again recovers from it and counts all 3,100 documents (`rig_replicas.py --only promotion`).
