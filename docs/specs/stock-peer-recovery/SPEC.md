# Stock peer recovery: a stock shard copied between a primary and a new copy

## Serves

[ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md), milestone M4 (a Rust data node holds stock index shards), slice S4 of the M4 plan. A replica or relocation target on a Rust node gets its copy from the primary, and a Rust primary gives copies to new replicas, Java or Rust, with the steps and checks of stock OpenSearch 3.10.0's peer recovery (`server/src/main/java/org/opensearch/indices/recovery/`).

## Change

`oss-stock-engine` gains `recovery/`, sans-IO over S1's `LocalShard`: it reads and writes the shard's directory and translog, and the caller (S5, the node) moves the messages and owns timers, retries and the replication tracker.

- `metadata`: `Store.MetadataSnapshot` of a commit (`loadMetadata`): every file with length, footer checksum (base 36), the Lucene version that wrote it, and the first 1 MiB of `.si` and `segments_N` files as their hash; the commit's user data and live document count. `recovery_diff` (`MetadataSnapshot.recoveryDiff`): identical, different and missing, grouped per segment and per commit, so one differing file sends its whole group.
- `files`: `MultiFileWriter`: chunks written to `recovery.<id>.<name>` temporary files in position order (a chunk ahead of its file's position waits, bounded in bytes), each finished file checked against the length and checksum it was announced with, synced; `rename_all` moves them over; dropping the writer before that removes them.
- `target`: `RecoveryTarget` (`PeerRecoveryTargetService` plus `RecoveryTarget`): the starting sequence number (`recoverLocallyUpToGlobalCheckpoint`: the local translog replayed only up to the persisted global checkpoint, then the safe commit's local checkpoint plus one, or unassigned), the target's metadata for the start request, then `files_info`, `file_chunk`, `clean_files` (rename, delete what the source's commit does not name, verify, a new empty translog at the given global checkpoint, the commit pointed at it), `prepare_for_translog` (open the engine without replaying the translog), `index_translog_ops` (apply as a replica, answer the local checkpoint), `finalize` (global checkpoint, sync, trim above, flush when operations are uncommitted).
- `source`: `RecoverySource` (`LocalStorePeerRecoverySourceHandler` plus `RecoverySourceHandler`): sequence-number based when the target's history is this shard's and the translog holds every operation from the target's starting number, else file based from the safe commit (held for the recovery). The file step sends the diff's file list, chunks of at most the chunk size with at most the given number in flight, then `clean_files` with the global checkpoint; `prepare_for_translog`; the operation step sends the operations from the starting number to the highest sequence number at the time tracking starts, in batches bounded in bytes; `finalize` with `trim_above_seq_no` one below the starting number. Retention leases and tracking are steps the caller runs on its replication tracker when told.
- `LocalShard` gains `open_skipping_translog` (`openEngineAndSkipTranslogRecovery`), a translog replay bounded above, a hold on a commit that the deletion policy keeps until released (`acquireSafeIndexCommit`), a hold on the translog from a sequence number on that flushes do not trim past (`acquireHistoryRetentionLock`), and history read from the translog (`hasCompleteHistoryOperations`, the changes snapshot).

Not in this slice: the transport handlers, the recovery settings' plumbing, throttling by `indices.recovery.max_bytes_per_sec`, the retention lease state file and `PrimaryContext` hand-off (S5, which owns the replication tracker), operations read from Lucene's soft-deletes history (the translog is the only history source; a target whose start is below it gets a file-based recovery, which Java also falls back to).

## Acceptance criteria

- AC-1: `metadata` over a shard directory stock 3.10.0 wrote equals what Java's `Store.MetadataSnapshot.loadMetadata` gives for it, file by file (name, length, checksum, written by, hash), plus user data and document count.
- AC-2: `recovery_diff` puts every file of a segment or of the commit in different when one of its group differs, and in missing those the target lacks (the cases of `StoreTests.testRecoveryDiff`).
- AC-3: A shard's files sent through `MultiFileWriter` in chunks, out of order within the window, end byte-identical; a chunk that breaks the announced length or checksum is refused with the file named, and no temporary file is left after a refusal, a cancel or a drop.
- AC-4: A file-based recovery into an empty target, of a shard stock 3.10.0 wrote with operations in its translog above the commit, ends with a target that holds the same live documents and checkpoints, whose commit names a new translog, and whose segment files are the source's own bytes (the only Rust-written file is `segments_N`, which Java opens per the local engine's AC-4).
- AC-5: The starting sequence number replays the local translog only up to the persisted global checkpoint, and is unassigned for an empty directory, a missing translog or a commit with no safe point.
- AC-6: A Rust source and a Rust target, with the caller moving messages in memory, finish file based (empty target, target with another history) and sequence-number based (target behind by operations the source's translog holds), with writes on the source while operations are sent: both end with the same live documents and the target's local checkpoint at the source's highest sequence number; the sequence-number based one sends no file.
- AC-7: Chunks in flight never exceed the limit, each is at most the chunk size, and operation batches are bounded in bytes; a cancel at any step (start, files, cleaned, operations; file based and sequence-number based) releases the source's commit and history holds and leaves the target with no temporary file.
- AC-8: The operation step ends when the last batch closes on the size limit or nothing is left to send (one batch is always sent), and is refused when the operations sent do not cover the range from the starting sequence number to the highest one sampled.

## Test plan

- AC-1: `tests/recovery_target.rs` against `tests/fixtures/engine/java-written` and `store-metadata.txt`, printed by `StoreMetadata.java` (recipe in the fixture README).
- AC-2: `recovery/metadata/tests.rs`, named after the Java cases.
- AC-3, AC-5: `recovery/files/tests.rs`, `tests/recovery_target.rs`.
- AC-4: `tests/recovery_target.rs`.
- AC-6, AC-7, AC-8: `tests/recovery_sim.rs`, `tests/recovery_cancel.rs`.
