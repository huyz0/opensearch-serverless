# Stock shards on a Rust node: a recovering copy's lease

## Serves

[ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md), M4 acceptance: a Rust primary sending a peer recovery keeps the recovering copy's peer-recovery retention lease as Java's `RecoverySourceHandler` does, so that the copy's history is retained once it is in sync and a later recovery of it can be operation-based. Until now a Rust primary told the recovery it used no leases and made none for the copy: a copy recovered from it had no lease, and its history was not retained for it.

## Change

- `crates/node/src/stock/stock_shards/source_leases.rs`: the target's lease as the primary's tracker holds it decides the recovery with the rest, as Java's `innerRecoveryToTarget` looks it up: a lease retaining from `n` allows an operation-based recovery from `n` or later; with no lease the recovery is file-based, unless the primary does not yet use leases in peer recovery (some copy lacks its lease, Java's `useRetentionLeasesInPeerRecovery`), when an operation-based recovery creates the lease before the operations; a file-based recovery drops the target's old lease before the files and makes a new one once they are sent, before clean files (`createRetentionLease`: the primary's own lease cloned, else one retaining from the recovery's start). Each change is made under a primary operation permit on the copy the recovery began on, persisted on the primary and written to its copies as a `RetentionLeaseSyncAction` (`StockShards::change_retention_leases` in `lease_sync.rs`), the step waiting for it. A primary not taking operations here (relocated, handing off, replaced) delays the recovery, which the target asks again for; a change, persist or sync that fails fails it.
- `translog_wire.rs`: the translog operation's wire form, moved out of `primary_source.rs` to keep it under the module size.

## Acceptance criteria

- AC-1: A file-based recovery drops the copy's old lease before any file is sent and, by the clean files step, gives it a clone of the primary's lease; the primary persists the set and the copy holds it. A primary with no lease of its own adds one retaining from the recovery's start.
- AC-2: An operation-based recovery keeps a lease that retains its start and sends no file. A copy with no lease recovers from files while every copy has its lease; while some copy lacks one, it recovers from operations, its lease created before them and persisted.
- AC-5: A lease change that is not persisted fails the recovery, which is then no longer registered and may run again.
- AC-3: A copy recovered from a Rust primary holds the primary's leases, its own among them.
- AC-4: On the stock rig, the Java replica a member's primary recovered holds its own peer-recovery lease besides the primary's (`rig_leases.py`, case `rust-source`). The build before this change fails it.

## Test plan

AC-1, AC-2, AC-5: `source_leases_tests.rs`. AC-3: `primary_source_tests.rs`. AC-4: `docs/specs/stock-retention-leases/rig_leases.py` against `rig.py up --nodes 2`.

## S3 request budget

Unchanged: stock copies and their lease files are on the member's local disk; syncs are transport messages.

## Switch

Behind `serverless.node.stock_shards` (off by default), as every stock copy. No switch of its own: Java always keeps these leases.

## Risks

- A lease write to a copy that does not answer holds the recovery up to thirty seconds a copy before it fails or goes on, as the sync's deadline says.
- Java waits for a primary operation permit; here a permit not free at once (a hand-off blocking them) delays the recovery, which the target asks again for.
- Whether leases are used in peer recovery is read from the tracker at each recovery, where Java's shard keeps it once set.
- A recovery cancelled after a lease change leaves the lease, as Java's does; it expires with the retention period.
