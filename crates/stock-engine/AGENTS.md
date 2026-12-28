# oss-stock-engine: agent notes

Read [README.md](README.md) first, and the root [AGENTS.md](../../AGENTS.md) for the invariants.

Local rules:

- Stock family (ADR 0218's crate families): depends on core and `oss-stock-*` crates only, never a serverless crate. Only oss-node may depend on it, and only under its `stock` feature.
- The translog must stay byte-for-byte what stock OpenSearch 3.10.0 writes for the same steps (`tests/translog_java.rs`). A format change is a new Java fixture set, recorded with `tests/fixtures/translog/TranslogFixtures.java`, never an edit to the recorded files.
- Nothing is part of the translog until a sync has fsynced the operations and then the checkpoint; bytes past a checkpoint's offset are never read. Keep that order: `tests/translog_crash.rs` fails if it changes.
- No object store: the translog is local disk only, through `TranslogDisk`.
- A `LocalShard` directory must read in Java as Java's own does: `tests/fixtures/engine/record.py rust`. `tests/engine_crash.rs` holds synced operations.
- `recovery::metadata` equals Java's `loadMetadata`: `store-metadata.txt` (`record.py metadata`).
