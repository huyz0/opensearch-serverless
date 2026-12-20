# oss-quorum-log

The replica of a node's quorum write log, for indices in the `ebs` storage mode ([ADR 0901](../../docs/adr/0901-quorum-write-log-for-ebs-indices.md), [spec](../../docs/specs/ebs-quorum-log/SPEC.md)). A replica holds the log frames of up to `MAX_WRITERS` writers in one segmented journal with group fsync, keeps each writer's seal floor and highest epoch durable, answers append, seal, recover and read requests, and drops the epochs a writer's register no longer lists when told to. It never talks to the network or the object store.

## Owns
The replica state machine, its segmented journal, the incarnation id and the `Disk` seam the journal writes through.

## Depends on
Nothing in the workspace.

## Entry points
`src/lib.rs` re-exports them:

- `QuorumReplica::open(Box<dyn Disk>)` over `FsDisk::new(dir)`; then `append`, `seal`, `recover`, `read`, `read_live`, `incarnation`, and for upkeep `held_epochs` (`HeldEpochs::stale`) and `forget(writer, register_floor, listed)`.
- `CountingDisk::new(disk, counts)` counts a journal's disk operations into a shared `DiskCounts` (`get`, then `DiskCount::optimistic_ops` and `pessimistic_ops`), for the EBS cost meter.
- `Refusal` names every refusal; `OpenError` every reason a journal will not open.
