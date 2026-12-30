# Stock shards on a Rust node: a replica's retention leases

## Serves

[ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md), milestone M4 acceptance: a stock copy on a Rust member keeps the retention leases its primary syncs, as Java's replica does, so that when it is promoted or handed a relocating primary's context its tracker starts from them, and the gateway allocator is told them. Until now a Rust replica dropped every lease sync, a promoted or relocated Rust primary started with no leases, and a Java copy recovering from a Rust primary was sent an empty set, so the next Java primary had no peer-recovery lease to choose an operation-based recovery with. This is the replica half; the Rust primary creating, renewing and syncing leases is the next change.

## Change

- `crates/node/src/stock/stock_shards/state_file.rs`: the frame and generations of a copy's `_state` files (`MetadataStateFormat`), split out of `shard_state.rs`, which keeps the shard state's document.
- `crates/node/src/stock/stock_shards/lease_state.rs`: the lease file `_state/retention-leases-<n>.st` (`RetentionLeases.FORMAT`: `primary_term`, `version`, `leases` of `id`, `retaining_sequence_number`, `timestamp`, `source`, checked as Java's constructors check them), and `Leases`, what a replica holds: a set taken only when it supersedes the one held (`updateRetentionLeasesOnReplica`), persisted only when it supersedes the one persisted (`persistRetentionLeases`).
- `Slot.leases`: loaded from the copy's disk when it opens over its own files, and in a peer recovery when its engine opens for the operations (`PREPARE_TRANSLOG`, as `innerOpenEngineAndTranslog` loads them); a file that does not read fails the open or the step, as Java's. A recovering copy holds none until then, and a file-based recovery writes its new, empty set over whatever the directory held once the files are cleaned (`cleanFiles`).
- The replica phases of `RetentionLeaseSyncAction` and `RetentionLeaseBackgroundSyncAction` take and persist the leases they carry (`replica_syncs.rs`); a set Java would refuse, or one not persisted, fails the phase.
- A recovery's operation batches carry the primary's leases: a Rust target takes them before applying the batch and persists them once it finalizes (`RecoveryTarget`). A Rust source sends its tracker's leases as they stood when the operations started (`primary_source.rs`), not an empty set.
- A primary opened over its files, a promoted replica and a relocation target handed its context start their tracker from the copy's leases before activating primary mode (`Group::lead`, `Group::handed`).
- The store listing of a copy held open lists its peer-recovery leases: a primary's tracker's, a replica's synced ones (`TransportNodesListShardStoreMetadataHelper`); a copy only on disk lists none, as Java's.

## Acceptance criteria

- AC-1: A lease file stock 3.10.0 wrote reads; one written here reads back; a document Java's parser or constructors refuse is refused; a superseding set is persisted once, as the next generation, the older ones removed.
- AC-2: A Rust replica takes and persists the leases of a recovery's operations and of both lease syncs; an older set is not taken; a set Java refuses fails the replica phase and changes nothing.
- AC-3: A promoted Rust replica, and a relocation target handed its context, lead with the leases the copy took as a replica; a primary reopened over its files, and an operation-based recovery over its directory, start from the leases it persisted; a lease file that does not read fails the open, while a file-based recovery writes a new set over it.
- AC-4: The store listing of a copy held open names its peer-recovery leases and no other, a primary's from its tracker; a copy only on disk lists none.
- AC-5: A copy recovered from a Rust primary holds the primary's leases.
- AC-6: On the stock rig, a Java primary's replica on the member persists the primary's leases as one `retention-leases-<n>.st`; once the member's replica is promoted, the Java copy that recovers from it holds those leases (`rig_leases.py`). The build before this change fails it: no lease file is written.

## Test plan

AC-1: `lease_state_tests.rs` against `fixtures/java-retention-leases-1.st`. AC-2 to AC-5: `lease_tests.rs`, `on_disk_tests.rs`, `relocation_tests.rs`, `primary_source_tests.rs`. AC-6: `rig_leases.py` against `rig.py up --nodes 2`.

## S3 request budget

Unchanged: stock copies and their state files are on the member's local disk.

## Switch

Behind `serverless.node.stock_shards` (off by default), as every stock copy. No switch of its own: Java always keeps them.

## Risks

- A Rust primary still creates, renews, expires and syncs no lease of its own, and persists none: a Rust primary restarted starts from the leases it held as a replica, or none. That is the next change.
- A lease file is written under the copy's lock, synced to disk, on each superseding sync (Java's every 30 s per shard and on each lease change), as Java writes it under its own lock.
