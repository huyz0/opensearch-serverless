# oss-stock-engine

The stock index engine's pure parts, ported from OpenSearch 3.10.0 for a Rust node that is a member of a stock cluster ([ADR 0218](../../docs/adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md), phase 3; [spec](../../docs/specs/stock-engine-core/SPEC.md)). The translog, in the file format a Java node reads and writes, the sequence-number trackers, and the local shard engine (`InternalEngine` over `oss-shard-engine`'s Lucene writer, [spec](../../docs/specs/stock-local-engine/SPEC.md)) whose shard directories a Java node opens. No node wiring, no object store.

## Owns
- `translog`: a shard's translog directory (`translog-<gen>.tlog`, `translog-<gen>.ckp`, `translog.ckp`), its generations, sync, roll, trim and recovery, and the `TranslogDisk` seam it writes through.
- `engine`: `LocalShard`, one stock shard on a local directory: primary writes, replicated operations in any order, translog recovery, flush with Java's commit user data, and `CombinedDeletionPolicy` keeping the safe commit.
- `seqno`: `SequenceNumbers`' sentinels and helpers, `LocalCheckpointTracker`, retention leases and `ReplicationTracker` (global checkpoint, in-sync copies, peer-recovery leases), sans-IO.

## Depends on
`oss-transport` (core) for `StreamInput`/`StreamOutput` encodings; `oss-doc` and `oss-shard-engine` (core) for OpenSearch's Lucene documents and the shared shard engine; `lucene-index` and `lucene-store`; `crc32fast`.

## Entry points
`src/lib.rs` lists the modules:

- `engine::LocalShard::create(dir, disk, mapping, term, clock)` for a new shard, `LocalShard::open` for one on disk (answers how many translog operations it replayed); `index`, `delete`, `apply(&Replicated)`, `sync`, `refresh`, `flush(force)`, `get`, `set_global_checkpoint`, `set_primary_term`.
- `translog::Translog::create_empty(disk, uuid, gcp, term, generation)`, then `Translog::open(Arc<dyn TranslogDisk>, uuid, term, buffer_size)`; `add`, `sync`, `roll_generation`, `trim_operations`, `trim_unreferenced_readers` (by `deletion_policy()`), `snapshot(from, to, required_full_range)`, `read(location)`, `close`.
- `translog::FsDisk::new(dir)` for a real directory; `translog::MemDisk` for tests, with `crash(torn)` to lose power.
- `translog::read_global_checkpoint`, `read_min_translog_generation`; `Checkpoint`, `TranslogHeader` and `Operation` codecs.
- `seqno::{min_seq_no, max_seq_no, load_commit_info}` and the sentinels.
- `seqno::LocalCheckpointTracker::new(max_seq_no, local_checkpoint)`; `seqno::ReplicationTracker::new(allocation_id, settings, term, global_checkpoint)`, then `update_from_cluster_manager`, `activate_primary_mode`, `mark_allocation_id_as_in_sync` (answers `InSync::Pending` instead of blocking; `update_local_checkpoint` answers true when it completes, and a copy a cluster state drops disappears from `checkpoint_state`), `global_checkpoint`; lease calls return the `RetentionLeases` to sync.
