# Stock shards on a Rust node: a replica follows a primary promoted elsewhere

## Serves

[ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md), milestone M4 (a Rust data node holds stock index shards), slice S5d of the M4 plan, its second part. When the manager promotes another replica of a shard, the new primary's first replica phase reaches a Rust replica under a newer primary term. Before this, the Rust replica refused it, so the new primary failed the copy and it recovered again from scratch. Now the replica follows the new primary, as a Java replica does at 3.10.0 (`IndexShard.innerAcquireReplicaOperationPermit`), and applies its primary-replica resync.

## Change

- `crates/stock-engine/src/engine/open.rs`: `LocalShard::open_at_global_checkpoint` opens like `open`, but replays the translog only up to the global checkpoint the translog persisted. It is the engine half of `IndexShard.resetEngineToGlobalCheckpoint`: the commits above the checkpoint are rolled back on open, and the operations above it stay in the translog only.
- `crates/stock-engine/src/engine/recovering.rs`: `LocalShard::restore_local_history_from_translog` replays every translog operation above the processed checkpoint (`restoreLocalHistoryFromTranslog`).
- `crates/node/src/stock/stock_shards/replica_permit.rs`: a replica phase under a newer term than the copy's is a term transition, run under the copy's lock before the phase:
  1. The copy takes the request's global checkpoint, unless it is past its local checkpoint.
  2. If the copy holds operations above its global checkpoint, it is reset to it: synced, flushed, closed, and opened again at the checkpoint under the new term (`slot.rs` `reset_to_global_checkpoint`).
  3. Otherwise it only takes the new term, which rolls its translog.
  4. A copy still recovering, or one leading a group here, refuses the newer term, as Java refuses a shard not started. Java's `IndexShardNotStartedException` carries the shard's state, which this member's transport does not write, so the refusal is an illegal state naming the copy's state. The new primary fails the copy on either.
  - A transition that fails (the sync, the flush or the reopen) shuts the copy and lets it go, so the data plane reports it failed, and is logged at error. This is Java's `failShard("exception during primary term transition")`.
  - The transition and the reset are logged, with the term, global checkpoint, max sequence number and operations replayed.
  - A reset that finds no commit at or below the global checkpoint fails rather than keep operations above it.
  - The reset runs under the copy's lock, as every replica phase here does, so reads of the copy wait for it as well. Java serves reads from a read-only engine meanwhile.
- `crates/node/src/stock/stock_shards/replica_writes.rs`: `internal:index/seq_no/resync[r]` is taken (`TransportResyncReplicationAction.performOnReplica`):
  1. the primary's max seen auto-id timestamp is taken;
  2. each operation is applied at its sequence number and term;
  3. when the request names a trim point, the translog rolls and drops the earlier terms' operations above it;
  4. the translog is synced.
- `crates/node/src/stock/stock_shards/promotion.rs`: a promotion replays the translog's history above the processed checkpoint before it fills gaps. A copy reset for a primary that then failed before its resync finished gets back what the reset reverted.

Not in this slice:
- `max_seq_no_of_updates_or_deletes` taken from the permit (the engine keeps no such marker yet).
- **The term transition's 30 minute wait for in-flight operations.** Every replica phase here runs under the copy's lock, so nothing is in flight.
- **A relocation's hand-off** (part 3).
- **A rig run where the reset itself runs.** On the rig the global checkpoint had reached the max sequence number when the primary was cancelled, so the copy took the term without a reset. The reset is covered by the engine and node tests.

## Acceptance criteria

- AC-1: `LocalShard::open_at_global_checkpoint` on a copy holding operations 0 to 3 with its global checkpoint at 1 opens at local checkpoint and max sequence number 1, under the new term, without documents 2 and 3. A resync's operation 2 at the new term, with earlier terms trimmed above 1, survives a reopen, and document 3 stays gone.
- AC-2: `LocalShard::restore_local_history_from_translog` on such a reset copy replays operations 2 and 3, the second time nothing.
- AC-3: A Rust replica holding writes 4 and 5 of term 1 above its global checkpoint 3 takes a resync of term 2 trimming above 3 with operation 4: it answers local checkpoint 4 and holds the resync's document 4, not the old 4 or 5. Its translog holds only operation 4 of term 2 above 3, and the copy is at term 2.
- AC-4: The old primary's bulk of term 1 is then refused as too old. So is a global checkpoint sync of term 1 after one of term 2.
- AC-5: A replica with nothing above its global checkpoint takes a refresh of term 2 by taking the term only, keeps every document, and takes an empty resync.
- AC-6: A primary held here refuses a replica phase of a newer term, naming itself as a primary, and keeps its term.
- AC-7: On the stock rig, a primary on `stock-1` with replicas on `stock-0` and the Rust member has its copy cancelled. The manager promotes `stock-0`, and the Rust replica follows it under the new term, keeping its allocation id. After more writes all three copies are in sync, and `stock-0`'s global checkpoint covers all 3,100 operations (`rig_replicas.py --only follow`).
- AC-8: A Rust replica holding operations 0, 1 and 3 with its global checkpoint at 0, reset by a refresh of term 2, and then promoted at term 3 before any resync, holds local checkpoint and max sequence number 3, and its resync sends operations 1 and 3 again.
- AC-9: A reset whose reopen fails (the translog gone from the disk) is refused as an illegal state, and the copy is let go, so the next replica phase finds no such shard.
- AC-10: The new primary's own write at 5 under term 2, sent before its resync, resets the copy and is applied. The resync of 4 trimming above 3 then keeps it, and the copy answers local checkpoint 5.
