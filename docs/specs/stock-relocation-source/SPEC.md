# Stock shards on a Rust node: a primary relocating off a Rust member

## Serves

[ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md), milestone M4 (a Rust data node holds stock index shards), slice S5d of the M4 plan, part 3b. When the manager moves a stock primary off a Rust member (a filter change, a drain, a `move` reroute), the Rust primary hands its role to the target, as a Java primary does at 3.10.0, and writes go on with no failure. Until now a Rust primary refused a relocation's `start_recovery` by name. The design was decided by two reviews and a tie-break: `/mnt/project-files/stock-mode/m4-relocation-options.md`, "Decision". The target side is [stock-relocation-target](../stock-relocation-target/SPEC.md).

## Change

- `crates/node/src/stock/stock_shards/permits.rs`: a primary's operation permits (`IndexShardOperationPermits`). A write or broadcast holds one from before its primary phase until its replica phases are answered. A block refuses new permits and waits for the held ones, never under the copy's lock.
- `crates/node/src/stock/shard_actions/replicate.rs` and `broadcast.rs`: `Replicate::permit` (default none), held across a write's or broadcast's primary and replica phases.
- `crates/node/src/stock/stock_shards/relocation_source.rs` (`IndexShard.relocated`):
  - **The permit check.** A relocated primary refuses a write or broadcast with `NodeClosedException`, which the Java coordinator routes again on a later state. A primary blocked for its handoff refuses the same way.
  - **Handoff start.** It blocks the permits and drains them for up to 30 minutes, then checks that the applied state still shows the copy relocating to the target (`verifyRelocatingState`). Then it freezes the group (`startRelocationHandoff`) and builds the context: the tracker's checkpoints, and the applied state's routing table for the shard.
  - **Handoff start, refused.** The group refuses to freeze while a copy is still being marked in sync: Java drains those under its permits, while here they wait apart.
  - **Handoff end.** If the target takes the context and the applied state still relocates the copy to it (`verifyRelocatingState` again), the copy is no longer the primary (`completeRelocationHandoff`). Otherwise the copy stays the primary (`abortRelocationHandoff`) and the recovery fails; a target that took the context then fails too.
  - **Cancelled relocation.** Java fails a relocated copy whose relocation changes (`IndexShardRelocatedException`). A relocated copy here, asked for primary work under a state that still routes it but no longer relocates it to the target it handed off to, reports itself failed with no term, as a copy failing itself does. It reports once; a report the manager did not take is owed again. A copy the state dropped relocated as planned and is not reported.
- `crates/node/src/stock/stock_shards/primary_source.rs`: after `finalize`, a primary relocation hands off before `start_recovery` is answered (`RecoverySourceHandler.finalizeRecovery`). A relocated copy starts no recovery of another copy.
- `crates/node/src/stock/stock_shards/primary_group.rs`: start, complete and abort a handoff; `is_relocated`.

A relocated copy still takes the new primary's replica phases until the state drops it: the context keeps it tracked.

Not in this slice:
- **Peer recovery retention leases** in the handed context (none are kept by a Rust primary).
- **Queuing writes during the block.** Java queues them and runs them after; here they are refused and routed again.
- **Failing a cancelled relocation when the state is applied.** The check runs when primary work is asked of the copy, so a relocated copy that gets none is failed only once it does, or closed when the state drops it.
- **Failing the shard on a drain timeout.** Java fails the shard when its operations do not drain in 30 minutes; here only the recovery fails and the copy stays the primary.
- **A finish failure after the handoff.** Releasing the recovery's holds runs after the handoff; if that fails, the start is answered with the failure, and both copies fail, as after any failure past the handoff.
- **A failure report sent off the write thread.** The one report a cancelled relocation sends runs on the refused request's thread, bounded by the report deadline.

## Acceptance criteria

- AC-1: A Rust primary relocating to another member hands off its context once the target's recovery is finalized; the target leads at the source's checkpoints and replicates to the source until the state drops it.
- AC-2: The relocated source refuses a write with `NodeClosedException`.
- AC-3: The relocated source takes the new primary's replica phase.
- AC-4: A handoff waits for a permit held when it begins, and a write while the permits are blocked is routed again.
- AC-5: A handoff the target refuses, or one whose relocation is cancelled while the context is sent, leaves the source the primary, taking writes, its handoff aborted; the target's recovery fails.
- AC-6: A relocation cancelled or moved to another target after the handoff fails the source once; one the manager did not take is reported again; a relocation done as planned reports nothing.
- AC-7: A relocated source starts no recovery of another copy.
- AC-8: Permits: a block waits for the held ones, refuses new ones, and gives up after its wait, unblocking.
- AC-9: On the stock rig, a Rust primary relocates to a Java node while a writer keeps writing. No write fails, the Java primary counts every acknowledged write, and its checkpoints reach its last operation (`rig_replicas.py --only relocate-off`).
