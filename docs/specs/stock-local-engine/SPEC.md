# Stock local engine: one shard engine for both modes, on a local directory for stock shards

## Serves

[ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md), phase 3 and milestone M4 (a Rust data node holds stock index shards), slice S1 of the M4 plan. Rule 3 of section 8 (code both modes need moves down into `core`) decides the shape: `oss-writer`'s port of `InternalEngine`'s write side (versions, the version map, the indexing and deletion planners, soft deletes, commit user data, merge and retention policies, realtime get) is already what a stock shard needs, so it moves into a core crate instead of being ported a second time.

## Change

Part 1, extraction (no behaviour change):

- New crate `oss-shard-engine` (`crates/shard-engine`, family `core`, layer 3) holds what is today `oss_writer::index`: `Shard`, `VersionMap`, `plan`, `VersionType`, `scan_live`, the merge, flush, growth and partition gates, k-NN mode, percolation, and `Shard::apply_recovered`, which applies one recovered operation given as plain fields (`Recovered`: id, source, deletion, sequence number, term, version, routing).
- Layers 3 and up shift by one (`oss-reader`, `oss-writer`, `oss-janitor`, `oss-replication`, `oss-stock-engine` to 4, `oss-coordinator` to 5, `oss-node` to 6, `oss-compat` to 7) so a core crate fits between `oss-doc` and its users.
- `oss-writer` keeps only the bucket-format parts: the pruning digest (`oss_format::PruningDigest`, `GeoRange`) and replay of a `WalRecord`, both as an extension trait over the moved `Shard`, and re-exports the crate as `oss_writer::index`, so every caller compiles unchanged except for one `use` of the extension trait.
- Commit ids today come from `oss_meta::new_id`; the core crate has its own copy of that `randomBase64UUID` (`ids.rs`), since `oss-meta` is serverless.

Part 2, the stock engine:

- `oss-stock-engine` gains `engine/`: `LocalShard`, one stock shard on a local directory, composing the moved `Shard` with the slice F translog and `LocalCheckpointTracker`, the way `InternalEngine` composes `IndexWriter`, `Translog` and the tracker. Index, delete and no-op on a primary (sequence numbers assigned) and on a replica (sequence numbers given); each operation added to the translog after Lucene accepts it; `sync` makes it durable; refresh opens a new reader; flush commits with Java's commit user data (`translog_uuid`, `history_uuid`, `local_checkpoint`, `max_seq_no`, `max_unsafe_auto_id_timestamp`, `min_retained_seq_no`) and trims the translog to the safe commit; `CombinedDeletionPolicy` keeps the last commit and the safe one. Opening an existing shard reads the last commit, recovers the translog above its local checkpoint, and replays it (`recoverFromTranslog`).
- The directory is lucene-rust's file-system `Directory`; the translog goes through `TranslogDisk`. Tests use the in-memory and fault-injecting variants.

Not changed: serverless behaviour, routes, request counts. Nothing in a default build reaches `oss-stock-engine`.

## Acceptance criteria

- AC-1: `oss_writer::index` is a re-export of `oss-shard-engine`; the crate holds no `oss_format`, `oss_meta`, `oss_cluster` or `oss_blob` dependency (the layering check), and every `oss-writer` and `oss-node` test that ran before the move passes unchanged, the no-stock test run (`scripts/no-stock-tests.py`) included.
- AC-2: `scripts/check-layering.py` with the shifted layers passes, and its selftest still fails a planted upward dependency.
- AC-3: A list of operations (indexes, updates, deletes, a delete of a missing id, external and `external_gte` versions, `create` and `if_seq_no` conflicts, a flush) applied through `LocalShard` and through stock OpenSearch 3.10.0's `InternalEngine` (recorded on a one-node 3.10.0 rig; a primary takes no no-op from a client, so no-ops are AC-8's) gives the same result per operation (result, version, sequence number, term, conflict) and the same live documents.
- AC-4: Lucene 10.6.0 (the Java one, from the 3.10.0 distribution) opens a shard directory only `LocalShard` wrote: `CheckIndex` clean; the commit user data holds every key above with values equal to `LocalShard`'s; every live document's `_id`, `_seq_no`, `_primary_term`, `_version` and `_source` read back equal.
- AC-5: `LocalShard` opens a shard directory and translog stock 3.10.0 wrote (a flushed commit plus unflushed operations in the translog) and holds after opening exactly the documents and checkpoints Java's engine reports for it.
- AC-6: After a crash at any disk write (fault-injecting directory and translog disk) and reopening, every operation whose `sync` returned is present, no operation is applied twice, and the local checkpoint is at least the last synced sequence number.
- AC-7: A flush with no new operations writes no commit; the translog keeps exactly the generations the safe commit and retention need, and older commits are deleted only when no newer safe commit is missing (`CombinedDeletionPolicy` cases ported from `CombinedDeletionPolicyTests`).
- AC-8: A replica-mode `LocalShard` applies operations with given sequence numbers out of order, fills gaps with no-ops only when told, and its processed and persisted checkpoints match Java's for the same order.

## Test plan

- AC-1, AC-2: the existing suites plus `scripts/check-layering.py` and `scripts/selftest-checks.py`; red when the move leaves a bucket-format import in the new crate.
- AC-3 to AC-5: `crates/stock-engine/tests/engine_java.rs` against `tests/fixtures/engine/`, recorded by `record.py` and `ShardDump.java` (recipe in its README); AC-4 by `record.py rust`, which needs Java and so runs at recording, not in `cargo test`.
- AC-6: `crates/stock-engine/tests/engine_crash.rs`; seen red by replaying the translog from one number late and by trimming the translog before the commit that holds its operations.
- AC-7: `engine/deletion_policy/tests.rs` (named after the Java tests it ports) and `tests/engine_local.rs`. AC-8: `tests/engine_local.rs`.

## S3 request budget

Unchanged: the extraction moves code without changing calls, and the stock engine writes only to local disk.

## Switch

None: the extraction changes no behaviour; the stock engine is unreachable until `oss-node`'s `stock` feature wires it (slice S5), and a node opts in with `serverless.node.stock_shards` (decision G).

## Risks

- The move touches many imports in `oss-node`; kept mechanical by the re-export.
- Layer renumbering touches docs/architecture.md and the `architecture` skill's table, shared with other threads: one-line hunks, rebased.
- The shared engine opens a reader only on a commit, so a refresh is a Lucene commit here (Java's is not). Bounded by refreshing only when Lucene changed, `CombinedDeletionPolicy` keeping only the safe and the newest commit, and `trimUnsafeCommits` on open rolling back to the safe one; a non-committing reader in the shared engine removes it. The safe commit is revisited at each flush, not after each translog sync as Java's `revisitIndexDeletionPolicyOnTranslogSynced` does, so the translog and an older commit stay until the next flush.
- Scope left to later slices, each named in VERIFIED: retention leases in `min_retained_seq_no` (Java 3.x always has peer-recovery leases; slice S4), merges (none run yet; when they do, soft-deletes retention must key on `min_retained_seq_no`), snapshotted commits, raising `max_unsafe_auto_id_timestamp` on retried auto-id writes, `fillSeqNoGaps` on promotion (the caller applies no-ops), and telling a tragic Lucene failure on a primary from a document refusal (both answer as refused, taking no sequence number).
- Java's engine has behaviour the serverless port left out because the node's write log replaced the translog (`DiscardingTranslogManager`): `LocalShard` adds it, never `Shard`, so serverless stays unchanged.
