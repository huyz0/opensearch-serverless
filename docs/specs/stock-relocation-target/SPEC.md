# Stock shards on a Rust node: copies relocating onto a Rust member

## Serves

[ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md), milestone M4 (a Rust data node holds stock index shards), slice S5d of the M4 plan, part 3a. When the manager moves a stock copy onto a Rust member (a filter change, a drain, a `move` reroute), the Rust member recovers it and, for a primary, takes over as primary, as a Java node does at 3.10.0. Before this, the data plane failed every relocation target onto a member by name, replicas included. The design was decided by two reviews and a tie-break: `/mnt/project-files/stock-mode/m4-relocation-options.md`, "Decision".

## Change

- `crates/node/src/stock/data_plane/plan.rs`: a relocation target of a stock index (not marked hybrid or ebs) is opened. A marked index's target is still failed by name.
- `crates/node/src/stock/stock_shards/`:
  - **Relocation targets recover like replicas.** `replicas.rs` and `shards.rs` recover and open a primary's relocation target as a replica is, by peer recovery from the primary.
  - **`recovery.rs`.** `Recoveries::assigned` also matches a target listed only on its relocating source (`relocating_node_id` and `relocation_id`). `start_recovery` carries `primary_relocation`. An attempt that fails after the primary context was handed off fails for good instead of retrying, since Java fails both copies.
  - **`handoff.rs`.** `internal:index/shard/recovery/handoff_primary_context` (`RecoveryTarget.handoffPrimaryContext`) reads the context's routing table (`IndexShardRoutingTable` in its thin form). It then activates the copy's group from the context (`activateWithPrimaryContext`): the tracker re-applies the last state this member applied, and the old primary stays tracked until the state drops it. A handoff sent again is taken once. A handoff is refused when it names no recovery under way, names a replica's recovery, or comes with a context whose entry for this copy is not at the copy's local checkpoint (Java asserts the last two).
  - **The engine stays with its recovery** until the recovery finishes and the data plane opens the copy. A relocated Java source refuses primary work rather than delegating it at 3.10.0, so nothing is routed to the target before the manager starts it.
  - **`replicas.rs` `open_replica`.** A primary's relocation target that was handed no context is not opened. One that was is opened with the cluster's mapping as its growth gate, as every primary opened here is. **`promotion.rs`** now sets the same gate on a promoted replica. It lacked one before: a fix to merged code, found by this slice's review.
  - **`slot.rs` `with_primary`.** Answers nothing for a copy whose recovery the data plane has not yet opened.
  - **`slot.rs`.** A new recovery attempt drops any group.
  - **`replica_permit.rs`.** A copy whose group is in primary mode (a primary, or a target handed its context) refuses replica phases after the stale-term check. Java only asserts this (`assertReplicationTarget`), so the check is a hardening.

Not in this slice:
- **A primary relocating OFF a Rust member** (part 3b). `start_recovery` with `primary_relocation` is still refused by the Rust source.
- **Peer recovery retention leases**, which Java creates when a context is activated (`ensurePeerRecoveryRetentionLeasesExist`). The handed group starts a fresh tracker with no leases. Until leases are carried over, a later recovery of a Java replica from this primary falls back to copying files rather than operations.
- **A handoff whose state is older than the context's cluster state version.** The tracker takes the context, then the older state, as Java's does; it is untested here.

## Acceptance criteria

- AC-1: A primary relocating onto the member as `t0` has its recovery started with `primary_relocation`, and its handed-off context is taken.
- AC-2: The opened target leads its group, at the source's local checkpoint, and replicates to the old primary until the state drops it.
- AC-3: A target whose source handed off no context is not opened. A handoff naming no recovery under way takes nothing, and a context that tracks the target behind its local checkpoint fails the recovery.
- AC-4: A target handed its context refuses a replica phase.
- AC-5: The data plane opens a stock relocation target and fails a hybrid one by name.
- AC-7: A target whose recovery fails after the handoff, even for a reason otherwise asked again, is failed, with no second start.
- AC-8: A handoff sent again is answered, and the first context stands. A handoff naming a replica's recovery is refused, and the replica stays a replica.
- AC-9: A new field written to a relocated primary waits on the cluster's mapping.
- AC-6: On the stock rig, a Java replica moves to the Rust member, then the Java primary moves to it. The Rust primary takes more writes, and a Java replica recovered from it counts all 3,100 documents (`rig_replicas.py --only relocate`).
