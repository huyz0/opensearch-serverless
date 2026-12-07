# Local copies on a reader node

## Serves

[ADR 0900](../../adr/0900-ebs-mode-with-pluggable-state-shard-copy-and-log-durability.md), in its hybrid mode: S3 stays the durable copy and a node keeps local copies of the shards it opens, as [extents](../extent-copy/SPEC.md). This spec wires the pieces of [shard-copy](../shard-copy/SPEC.md) and [extent-copy](../extent-copy/SPEC.md) into a node. Copying from a peer instead of S3, garbage collection of extents no commit names, and eviction come after it.

## Change

- Node-local variables, read once at start (the copy directory is a disk of this node, not a cluster choice):
  - `OSS_LOCAL_COPY_DIR`: the directory; empty (the default) is off and the node runs as before. The extents live in its `extents` subdirectory, so a directory named by mistake loses nothing outside that at start.
  - `OSS_LOCAL_COPY_BYTES`: the most bytes of extents held, at least 1 MiB; required with a directory.
  - `OSS_LOCAL_COPY_MAX_EXTENTS`: the most extents held (default 100,000, at most 10,000,000). The index reserves 160 B an extent from `open_indexes` at start (16 MiB at the default) and the node refuses to start if the pool cannot hold it.
  - `OSS_LOCAL_COPY_BYTES_PER_SECOND`: the copy's pace (default 128 MiB/s).
  - A directory together with `OSS_PAGE_CACHE_DIR` is refused: both would keep the same bytes on disk. Disk HNSW spill staging and skip-resident prefetch need the page cache's disk tier, so they are off on a node with local copies.
- With a directory, the reader's store is `LocalFirst` over the hedged S3 store: a range inside a held extent is read from disk, everything else as before. The writer's and janitor's calls do not go through it.
- At start the extent index is rebuilt from the `extents` subdirectory alone: a file named as an extent with that length is held; any other file, any past the bounds, and the staged file of a copy a crash cut short are deleted. No S3 request.
- Each shard open, once charged to `open_indexes`, hands its commit's file ranges to the copier. The extents no held extent covers go on a bounded queue (64 batches); a full queue drops the batch, counted, and never blocks the open. One background thread copies each queued extent from S3 with one ranged GET, paced, into the directory, and holds it. An extent whose copy failed is not queued again for 5 minutes (at most 10,000 remembered), and only the first failure of a run is logged. Closing the copies stops the thread at its next extent.
- With local copies on, an open's prefetch joins no ranges across gaps (gap 0), so a prefetch range lies inside one extent when the extents are held.

## Acceptance criteria

- AC-1: with no directory, the configuration has no local copies, the reader store is the hedged store alone, and the existing request-count tests pass unchanged.
- AC-2: a directory without `OSS_LOCAL_COPY_BYTES`, with less than 1 MiB, or together with `OSS_PAGE_CACHE_DIR` is refused with a message naming the variable; the bounds are read with their defaults.
- AC-3: after a shard's queued extents are copied, a ranged read of any of its files through the reader store makes no S3 request and returns the same bytes; a range outside the extents makes exactly the S3 request it made before.
- AC-4: copies stop at `OSS_LOCAL_COPY_BYTES` and `OSS_LOCAL_COPY_MAX_EXTENTS`: past them nothing more is copied or written, no S3 GET is made for the refused extent, and reads of it go to S3.
- AC-5: a restart over the same directory holds every complete extent file (and serves it with no S3 request), deletes a file of the wrong length and a file not named as an extent, and makes no S3 request.
- AC-6: a full queue drops the batch without blocking and counts it; an extent a held extent covers is not queued again, so a reopen queues nothing and makes no S3 request.
- AC-7: with local copies on, the open prefetch's gap is 0; off, it is the default.
- AC-8: a failed copy does not stop the batch's other extents and is not queued again within 5 minutes (no S3 request); closing the copies stops the worker at its next extent.

## Test plan

- AC-2: `crates/node/src/boot/config/local_copy.rs` unit tests.
- AC-1: `crates/node/src/assemble_reader_store.rs`; AC-7 and AC-3 through the search service: `crates/node/src/search_local_copy_tests.rs`.
- AC-3 to AC-6, AC-8: `crates/node/src/local_copy/tests.rs` over the emulator as S3 and a temp directory, counting the emulator's requests.

## Risks

- **Stale extents.** An extent of a blob the janitor deleted stays on disk, unread (no manifest names it), until extent GC; the byte bound stops new copies when it fills. Extent GC by current manifests is the next part.
- **First reads still go to S3.** A search that runs before its shard's copy finishes reads from S3 as today; the copy adds one ranged GET per extent per node, once. On a node that opens a shard only once and closes it, that is extra cost; the copy is meant for nodes that keep shards open (EBS mode).
- **Gap 0 costs requests on S3 opens.** With copies on, a cold open whose prefetch goes to S3 (every first open, and shards the bounds refused) joins no files 32 KiB apart, so it makes more ranged GETs than with copies off; inside one shard's segment blob a gap would have stayed inside the extent. Joining only within planned extents is the better rule and not built; to be measured before copies go on by default.
- **A held extent whose file is removed by hand stays held.** Reads of it pay a local stat and go to S3, and it is not copied again until restart, because the copier holds an extent before its file exists and a read cannot tell a removed file from one being copied.
- **The directory is not locked** against a second process using it.
- **Stats are not served yet.** `LocalCopies::stats` counts drops, refusals and failures; serving them in node stats comes with the wiring of peer copies.
- **Integrity.** A local extent of the right length is not checksummed until `Blob` carries a checksum.
