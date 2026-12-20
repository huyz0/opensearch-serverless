# Local copies on a reader node

## Serves

[ADR 0900](../../adr/0900-ebs-mode-with-pluggable-state-shard-copy-and-log-durability.md), in its hybrid mode: S3 stays the durable copy and a node keeps local copies of the shards it opens, as [extents](../extent-copy/SPEC.md). This spec wires the pieces of [shard-copy](../shard-copy/SPEC.md) and [extent-copy](../extent-copy/SPEC.md) into a node. Copying from a peer instead of S3 comes with slice 3 of the ADR, whose holdings records say which peer holds a shard; without them a node would have to probe peers.

## Change

- Node-local variables, read once at start (the copy directory is a disk of this node, not a cluster choice):
  - `OSS_LOCAL_COPY_DIR`: the directory; empty (the default) is off and the node runs as before. The extents live in its `extents` subdirectory, so a directory named by mistake loses nothing outside that at start.
  - `OSS_LOCAL_COPY_BYTES`: the most bytes of extents held, at least 1 MiB; required with a directory.
  - `OSS_LOCAL_COPY_MAX_EXTENTS`: the most extents held, and the most named by open shards (default 100,000, at most 10,000,000). The index, the named extents and the held shards' pins (EBS mode, docs/specs/ebs-copy-confirm) reserve 400 B an extent from `open_indexes` at start (40 MiB at the default) and the node refuses to start if the pool cannot hold it.
  - `OSS_LOCAL_COPY_BYTES_PER_SECOND`: the copy's pace (default 128 MiB/s). Since docs/specs/ebs-settings the pace is the cluster setting `indices.recovery.max_bytes_per_sec` (128mb), followed live; the variable is ignored with a warning.
  - `OSS_EBS_COPY_CONFIRM` and its `_WORKERS` and `_QUEUE`: EBS mode's copy confirmations over these copies, off by default (docs/specs/ebs-copy-confirm). Since docs/specs/ebs-settings these are the cluster settings `serverless.copies.holder.enabled`, `serverless.copies.confirm.workers` and `serverless.copies.confirm.queue`, read at start.
  - A directory together with `OSS_PAGE_CACHE_DIR` is refused: both would keep the same bytes on disk. Disk HNSW spill staging and skip-resident prefetch need the page cache's disk tier, so they are off on a node with local copies.
- With a directory, the reader's store is `LocalFirst` over the hedged S3 store: a range inside a held extent is read from disk, everything else as before. The writer's and janitor's calls do not go through it.
- At start the extent index is rebuilt from the `extents` subdirectory alone: a file named as an extent with that length is held; any other file, any past the bounds, and the staged file of a copy a crash cut short are deleted. No S3 request.
- Each shard open, once charged to `open_indexes`, hands its commit's file ranges to the copier. The extents no held extent covers go on a bounded queue (64 batches); a full queue drops the batch, counted, and never blocks the open. One background thread copies each queued extent from S3 with one ranged GET, paced, into the directory, and holds it. An extent whose copy failed is not queued again for 5 minutes (at most 10,000 remembered), and only the first failure of a run is logged. Closing the copies stops the thread at its next extent.
- With local copies on, an open's prefetch joins no ranges across gaps (gap 0), so a prefetch range lies inside one extent when the extents are held.
- Which extents the opened shards name is kept per shard (`index/shard`), each blob key once, at most `OSS_LOCAL_COPY_MAX_EXTENTS` named extents in all (one commit names at most that many; a commit naming none forgets its shard); past that the shards named longest ago are forgotten. Extents no shard names any more are let go: released from the index and their files deleted, under the lock that naming takes, so an open naming one again never finds its file about to go. No S3 request. That happens when a shard opens at a newer commit (the extents only its older commit named) and when a shard is forgotten.
- When the bounds refuse an extent, the copier makes room before refusing. The extents rebuilt at start that no shard names go first, taken in key order from a list the rebuild made, only as many as make room. Then the shards named longest ago go, one at a time, never the shard being copied. If even all other shards' bytes would not make room, nothing is let go. A refused extent is not queued again for 5 minutes.
- A queued extent no open shard names any more is skipped (no GET). One let go while it was being copied is let go again when the copy ends, so no file is left that the index does not hold; one named again meanwhile is held again.

## Acceptance criteria

- AC-1: with no directory, the configuration has no local copies, the reader store is the hedged store alone, and the existing request-count tests pass unchanged.
- AC-2: a directory without `OSS_LOCAL_COPY_BYTES`, with less than 1 MiB, or together with `OSS_PAGE_CACHE_DIR` is refused with a message naming the variable; the bounds are read with their defaults.
- AC-3: after a shard's queued extents are copied, a ranged read of any of its files through the reader store makes no S3 request and returns the same bytes; a range outside the extents makes exactly the S3 request it made before.
- AC-4: copies stop at `OSS_LOCAL_COPY_BYTES` and `OSS_LOCAL_COPY_MAX_EXTENTS`: past them nothing more is copied or written, no S3 GET is made for the refused extent, and reads of it go to S3.
- AC-5: a restart over the same directory holds every complete extent file (and serves it with no S3 request), deletes a file of the wrong length and a file not named as an extent, and makes no S3 request.
- AC-6: a full queue drops the batch without blocking and counts it; an extent a held extent covers is not queued again, so a reopen queues nothing and makes no S3 request.
- AC-7: with local copies on, the open prefetch's gap is 0; off, it is the default.
- AC-9: a shard's newer commit deletes the extents no shard names any more and keeps one another shard names; a full bound lets go first of only enough extents no shard names, then of the shard opened longest ago, never of the shard being copied, even when it is the oldest; an extent that cannot fit beside the copied shard's own lets nothing go and is not queued again; an extent let go while being copied leaves no file; none of it makes an S3 request.
- AC-8: a failed copy does not stop the batch's other extents and is not queued again within 5 minutes (no S3 request); closing the copies stops the worker at its next extent.

## Test plan

- AC-2: `crates/node/src/boot/config/local_copy.rs` unit tests.
- AC-1: `crates/node/src/assemble_reader_store.rs`; AC-7 and AC-3 through the search service: `crates/node/src/search_local_copy_tests.rs`.
- AC-3 to AC-6, AC-8, AC-9: `crates/node/src/local_copy/tests.rs`, with what shards name in `crates/node/src/local_copy/named.rs` over the emulator as S3 and a temp directory, counting the emulator's requests.

## Risks

- **Eviction follows opens, not reads.** A shard read often but not reopened (no new commit) is given up before one that refreshes often. Read-based ordering needs the reader to report use and is not built.
- **Churn when the shards opened outgrow the disk.** Each reopen of a shard given up copies its extents again, which can give up another shard whose reopen does the same: GETs then scale with reopens, bounded by the copy pace. Measure on the emulator with more open shard bytes than `OSS_LOCAL_COPY_BYTES` before copies go on by default; a minimum residence time is the likely fix.
- **An open that fails after it is charged still names its commit,** so the older commit's extents are let go while the node keeps serving it from S3; likewise a point in time over an older commit loses its local extents. Performance only.
- **Deleting a file being read is safe on Unix only.** A read that has not sent a byte falls back to S3; on Unix one already reading keeps the open file. On Windows the delete fails and is counted (`delete_failed`); the next start removes the file.
- **Stale extents of shards not reopened.** An extent of a blob the janitor deleted stays on disk, unread, until its shard opens at a newer commit or room is needed; a shard closed and not reopened keeps its extents until then. Shard closes are not reported to the copies.
- **First reads still go to S3.** A search that runs before its shard's copy finishes reads from S3 as today; the copy adds one ranged GET per extent per node, once. On a node that opens a shard only once and closes it, that is extra cost; the copy is meant for nodes that keep shards open (EBS mode).
- **Gap 0 costs requests on S3 opens.** With copies on, a cold open whose prefetch goes to S3 (every first open, and shards the bounds refused) joins no files 32 KiB apart, so it makes more ranged GETs than with copies off; inside one shard's segment blob a gap would have stayed inside the extent. Joining only within planned extents is the better rule and not built; to be measured before copies go on by default.
- **A held extent whose file is removed by hand stays held.** Reads of it pay a local stat and go to S3, and it is not copied again until restart, because the copier holds an extent before its file exists and a read cannot tell a removed file from one being copied.
- **The directory is not locked** against a second process using it.
- **Stats are not served yet.** `LocalCopies::stats` counts drops, refusals, failures and evictions; serving them in node stats comes with slice 3.
- **Integrity.** A local extent of the right length is not checksummed until `Blob` carries a checksum.
