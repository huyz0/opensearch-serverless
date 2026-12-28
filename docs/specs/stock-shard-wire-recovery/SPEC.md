# Stock shard wire: peer recovery and replicated syncs

## Serves

Milestone M4 of [ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md): a Rust data node holds primaries and replicas of ordinary stock indices beside Java data nodes. A copy starts by peer recovery from the primary, in either direction (Java primary to Rust replica, Rust primary to Java replica), a primary relocates by recovery plus a primary context handoff, and a primary keeps its copies' checkpoints and retention leases in step with replicated syncs, and resyncs its replicas after a promotion. This slice (S2 of the M4 plan) is the wire codecs those need; the state machines that drive them (S4) and the node wiring (S5) use them. Bulk's replica phase is in [stock-shard-wire](../stock-shard-wire/SPEC.md); the shard store listing (`internal:cluster/nodes/indices/shard/store[n]` and its batch form, files included) in [stock-shard-lifecycle](../stock-shard-lifecycle/SPEC.md).

## Change

`crates/stock-wire` gains two module directories at wire 3.10.0 (`WireVersion::SHELL`), each request and its answer read and written:

| Action | Request | Answer |
|---|---|---|
| `internal:index/shard/recovery/start_recovery` | `StartRecoveryRequest` | `RecoveryResponse` |
| `internal:index/shard/recovery/reestablish_recovery` | `ReestablishRecoveryRequest` | `RecoveryResponse` |
| `internal:index/shard/recovery/filesInfo` | `RecoveryFilesInfoRequest` | `TransportResponse.Empty` (no bytes) |
| `internal:index/shard/recovery/file_chunk` | `FileChunkRequest` | Empty |
| `internal:index/shard/recovery/clean_files` | `RecoveryCleanFilesRequest` | Empty |
| `internal:index/shard/recovery/prepare_translog` | `RecoveryPrepareForTranslogOperationsRequest` | Empty |
| `internal:index/shard/recovery/translog_ops` | `RecoveryTranslogOperationsRequest` | `RecoveryTranslogOperationsResponse` |
| `internal:index/shard/recovery/finalize` | `RecoveryFinalizeRecoveryRequest` | Empty |
| `internal:index/shard/recovery/handoff_primary_context` | `RecoveryHandoffPrimaryContextRequest` (`PrimaryContext`, `CheckpointState`) | Empty |
| `indices:admin/seq_no/global_checkpoint_sync` (and `[p]`, `[r]`) | `GlobalCheckpointSyncAction.Request` | `ReplicationResponse`; `[r]` `ReplicaResponse` |
| `indices:admin/seq_no/retention_lease_sync` (and `[p]`, `[r]`) | `RetentionLeaseSyncAction.Request` (`RetentionLeases`) | `ReplicationResponse`; `[r]` `ReplicaResponse` |
| `indices:admin/seq_no/retention_lease_background_sync` (and `[p]`, `[r]`) | `RetentionLeaseBackgroundSyncAction.Request` | `ReplicationResponse`; `[r]` `ReplicaResponse` |
| `internal:index/seq_no/resync` (and `[p]`, `[r]`) | `ResyncReplicationRequest` | `ResyncReplicationResponse`; `[r]` `ReplicaResponse` |

The `[p]` and `[r]` phases wrap a request in the existing `bulk::Concrete`. `Translog.Operation` (index, delete, no-op) is coded in `replication/operation.rs`: bare, as a resync carries operations, and framed by an int size and a CRC32 of its bytes, as recovery carries them (`Translog.readOperations`); a checksum that does not match is refused before the operation is read. Only the formats a 3.10.0 peer writes (index format 11, delete format 8) are read; an older format and the retired `CREATE` type are refused by name. `recovery::action` refuses any other recovery-family action (the segment replication and remote store ones) by name.

The primary context ends with the shard's `IndexShardRoutingTable` of `ShardRouting`s, whose codec lives in `oss-stock-cluster-state`, a crate in this crate's own layer that it may not depend on. The context is generic over the routing table, read and written by the caller's functions; `RawRouting` keeps it as its bytes, which is sound because it is the request's last field. The node (S5), above both crates, plugs in `oss_stock_cluster_state::routing`'s reader.

`oss-stock-engine` (S1) has its own translog file codec of the same operations; the engine may move to this crate's `Operation` later (a lower layer), which is the engine slice's call.

Not changed: no wiring into `oss-node`, no handler, no action registered on any node. A serverless `oss-node` build does not compile this crate, and no request count changes. One dependency added: `crc32fast` at the exact version the workspace already pins.

## Acceptance criteria

- AC-1: every row of `crates/stock-wire/tests/fixtures/recovery.txt` (28 rows written by `RecoveryRecordings.java` with the 3.10.0 classes of the rig's min distribution, each read back and rewritten by Java to the same bytes before it is recorded) decodes, consumes every byte, and re-encodes to the same bytes. The rows cover every message in the table above: starts with an empty store and relocating with files, reestablish, recovery answers with files and empty, files info, first and last chunks, clean files with and without a checkpoint, prepare, translog operations of all five shapes (index with and without routing and auto id, delete with and without routing, no-op) with two retention leases and with none, their answers, finalize with and without trim, a relocation's handoff with three checkpoint states and a two-copy routing table, the global checkpoint sync bare and as a replica request, both lease syncs, the resync with every operation kind, with none (refresh `true`), and as a replica request, and `ReplicationResponse` with two copies and with a failure.
- AC-2: every peer recovery and global checkpoint sync message the three-node stock 3.10.0 rig recording holds (`fixtures/stock-3.10.0/three-nodes`: 4 recoveries of 7 exchanges, 5 global checkpoint syncs; 66 frames) decodes and re-encodes byte for byte, and each recovery agrees with itself: the answer to its start names the files its files info named, each file's chunks end at its length with the checksum the clean files commit names, and each checkpoint sync's answer carries the checkpoint sent. The rig recovered its replicas before any write, so its `translog_ops` carry no operations (the test pins that count at 0); framed operations are proved on Java's own rows by AC-1 and AC-3.
- AC-3: values built in Rust, not decoded, encode to the recorded bytes of files info, the last file chunk, prepare, translog operations of every kind (checksums included), finalize, both recovery answers and the translog operations answer: the messages a Rust source or target sends. A resync replica request decodes to the operations, trim seq no and checkpoints the recorder set.
- AC-4: what is not ported is refused with `Error::Unsupported` naming it: the `CREATE` operation type, an unknown type, an index or delete format other than 3.10.0's, a recovery action outside the table, and a replicated sync action other than the four and their `[p]` and `[r]` phases (`replication::action`). A sync request read on its own (`read_bare`) with bytes left over is refused. A framed operation with a size under 4, a bad checksum or bytes left inside its frame, and a negative or oversized count, are refused as malformed.
- AC-5: every proper prefix of every recorded row is an error (for the handoff, every prefix that ends before its raw routing table). A count past the bytes left is refused before anything is allocated, and no list reserves more than 16 items ahead of what it has decoded: a 1 MiB message declaring as many items as it can, none of which decodes, holds under 64 KiB, for files info names, recovery and resync operations, retention leases, recovery answer file names and primary context checkpoints.
- AC-6: `scripts/tree-checks.sh` passes, every new source file under 500 lines; clippy with the workspace lints is clean for `oss-stock-wire`.

## Test plan

- AC-1, AC-3, AC-4 (actions): `crates/stock-wire/tests/recovery.rs`.
- AC-2: `crates/stock-wire/tests/recovery_live.rs`.
- AC-4 (operations): unit tests in `src/replication/operation_tests.rs`.
- AC-5: `a_cut_row_is_refused_not_misread` in `tests/recovery.rs`; `tests/recovery_alloc.rs`, its own binary for the process-wide counting allocator.
- AC-6: the tree checks and clippy.

## Recording

`RecoveryRecordings.java` compiles and runs against the jars in `target/stock-rig/install/min-3.10.0/lib` (`scripts/stock-rig/rig.py up` downloads the distribution, SHA-256 pinned in `dist.py`); `opensearch-3.10.0.jar` had SHA-256 `ca1db4ed10eb9af50413c7e61e148ec13a9c32f6ba9a13f4096211f0c133e4bb`. A byte change needs a new recording, never an edited row.

## S3 request budget

Unchanged. The crate makes no store request and is not compiled into a serverless node.

## Follow-ups

- A rig recording of a recovery with writes during it, so live `translog_ops` carry operations.
- A borrowing read of a file chunk's content and an operation's source, so the recovery path writes chunks without a copy, if S4 measures the copy.
- The exceptions a Java target retries on (`DelayRecoveryException`, `PeerRecoveryNotFound`, `RecoveryEngineException`, `IllegalIndexShardStateException`, `ShardNotFoundException`, a `MapperException` while applying operations) are for S4/S5 to send as Java does.

## Risks

- A Java peer of a version other than 3.10.0 in the cluster (rolling upgrade): the codecs speak 3.10.0 only, as the rest of the crate.
- `RawRouting` takes every byte left: used anywhere but as the last field it would swallow what follows. Only the handoff request uses it.
