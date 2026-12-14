# Snapshots of `ebs` indices from node disks

## Serves

EBS plan item 8, "Snapshots written from node disks". It was deferred on 2026-12-10 until the EBS-only data path existed. It lifts the 501 that [ebs-accept](../ebs-accept/SPEC.md) EA-i-b put on a native snapshot take of an index on node disks.

Since EA-vii, an `ebs` index's publish puts no segment object in the bucket. The manifest names each file as `t=<term>/<blob>@<offset>:<length>` (`FileLocation::OnDisks`), and the bytes live only in the local copies of holders and of the writer. Today such an index has no backup.

## Facts the design rests on (checked by both reviews)

**How a native take works today**
- A native take is shallow (ADR 0042):
  1. It reserves the name and publishes the marker.
  2. It reads each shard's published commit.
  3. It finishes by swapping in a record whose `files` carry each file's encoded location.
- The take runs inside the REST request, even with `wait_for_completion=false`.

**What reuses today's paths**
- `blob_key` resolves an `OnDisks` location to the same bucket key as a `Packed` range (`crates/format/src/keys.rs`).
- Restore copies any location through `blob_key` plus ranged reads.
- The janitor holds every blob of an incarnation that a marker or a snapshot names (`SnapshotPins`, `Everything`). It reads the pins on each pass, and its two-sighting rule (`minimum_unreferenced_millis`) covers a pass that read its pins before the marker existed.

**Who holds the bytes**
- Blob names come from the id source and are never reused, so a placed blob is immutable.
- No node holds a whole segment blob. Holders keep file ranges, and `place_segment` (`crates/writer/src/publish/upload.rs`) encodes the header only to work out the offsets. The header can be encoded again from the manifest: `encode_segment_header` over the blob's (name, length) pairs in offset order, whose length equals the first file's offset.
- `LocalCopies::read_on_disks` serves only shards this node has opened, refuses whole reads, has a 5 s budget and runs on the search lane, so the take cannot use it.
- The source that fits is the named-peers copy that scrub repair (EA-v-c) and holder copies (EA-ii-c2) use. It is seeded from the commit's `holders` and `writer` (ADR 0907) and ordered same zone first.
- Holders keep two generations of a shard, so a captured commit can lose every holder during a long take.

**Limits and existing behaviour**
- `oss-blob` has no multipart upload: a blob over 5 GiB cannot be PUT, which is also true of hybrid publish and of restore.
- A restore already refuses a captured `ebs` mode with 501 unless `index_settings` changes the mode (`restore_settings::apply` merges the overrides before the check).

## Decision (2026-12-14, two design reviews agreed; no tie-break)

**Chosen: (A), upload at take, deduplicated by blob.** After a shard's commit is captured and before the finish, the take makes sure every non-empty blob that the commit's `OnDisks` locations name is in the bucket at its key:
- **HEAD first.** One HEAD per blob. A blob already present (put there by an earlier take, or by a concurrent one) is neither read nor sent again.
- **Upload what is missing.** For each absent blob, the take encodes the header again from the manifest and streams each file's range from the named peers, same zone first. As the bytes pass it checks each file's length and its Lucene footer CRC, as stock export AC-5 does. Then it makes one PUT.
- **Record.** The record names each file of such a blob in the `Packed` form (`t=<term>/<blob>#<offset>:<length>`), which resolves to the same key. The record therefore names only blobs that are in the bucket, and a Java or older Rust reader can read it. Restore, pins and export need no change.

**Rejected options**
- **(B) The writer uploads on request.** It needs a live writer, which a lost writer zone does not leave (EA-viii). It also needs a new transport action and puts load on the write path.
- **(C) Deep copy every take.** Every take would cost the full size.
- **(D) Export only.** It leaves no native backup.

**Failure handling**
- **The captured commit loses its holders** (no peer serves a range). The take reads the shard's register again (one GET), captures the newest commit, and uploads what that commit adds. After 3 tries for one shard the take answers 503 and aborts: the name is released and the marker deleted. A later take does not upload again what this one put (the HEAD finds it).
- **Crash during the take.** A PUT is whole or nothing. Uploaded blobs stay pinned by the held register and the marker, as with any crashed take today.
- **Janitor race.** None. The marker is published before any capture, and a captured blob has been named by a manifest since it was created.
- **Concurrent takes of the same blob.** Both PUT identical immutable bytes. The only cost is the extra PUT. (Amended: compact blobs are written with `create_if_absent`; a reused one is looked for again after the janitor's fence, AC-11.)
- **Refused with 501 before any PUT:**
  - a blob over the single-object limit (5 GiB);
  - an upload total over `serverless.snapshots.take.ebs.max_upload_bytes`, because the take runs inside the request;
  - a node that has no peer source;
  - a header whose encoded length differs from the first offset.
- **Bad bytes.** A CRC or length mismatch fails the take and nothing is PUT for that blob.

**Restore: R(i).** A restore of an `ebs` snapshot stays 501 unless `index_settings` sets `index.serverless.storage.mode` to `hybrid`, and the message names that override. Defaulting to hybrid would silently change the bill. Restoring into `ebs` comes later.

**Stock export: a later slice (S2).** It reads files from holders through the same source and checks. Its target is outside the bucket, so it uploads nothing to the bucket.

**Switch:** `serverless.snapshots.take.ebs.enabled`, a persisted, dynamic cluster setting, default false. With it off, the take of an `ebs` index answers 501 as today and makes no request.
- It also needs the take switch and `serverless.storage.ebs.enabled`.
- The default stays off because a take spends PUTs, bucket storage and cross-zone bytes, the costs `ebs` was chosen to avoid. It is decided from booted numbers.
- `serverless.snapshots.take.ebs.max_upload_bytes` is dynamic, default 64 GiB.

## Requests

B is the number of compact blobs a take's commits need (after the amendment: each writer's blob's segment files, plus its commit points as a part of their own), and N is their total bytes. A new commit adds its new segments' blobs and one commit-point blob.

| Take | S3 requests | Peer reads | Cross-zone bytes |
|---|---|---|---|
| First | the hybrid take's requests, plus B HEADs and B PUTs, with no bucket GET of segment bytes | N / 1 MiB calls on the copy lane | at most N, and 0 when a same-zone holder serves every range |
| Repeated | B HEADs, plus one PUT for each blob new since the last take | only for those new blobs | at most the new blobs' bytes |

Requests scale with segments, not documents.

## Amendment: compact blobs (2026-12-14, tie-break 2-1)

A review of S1 found that a writer's segment blob carries the commit points (`segments_N`) of the commit that wrote it, and a later commit no longer names them. The header encoded from the files a later commit names is then shorter than the first offset, so every shard with more than one commit was refused, and the unnamed bytes may be on no holder.

- **Chosen (b): compact blobs under keys the snapshot owns** (reviewer A and the tie-break). For each writer's blob, the files a commit names are split into the segment's own files and its commit points. Each part becomes a compact blob in the same term container: `t=<term>/<stem>~<digest>.seg`, with the header encoded from its files, then the files back to back. The digest is SHA-256, truncated to 128 bits, over the writer's key and each file's (name, offset, length) in offset order. The same key therefore always means the same bytes.
  - A segment's own files do not change while it lives, so its compact blob keeps one key across takes and is put once. Commit points get a small blob per commit.
  - Presence is one HEAD. An object of another length at the key is Corrupt. A missing blob is written with `create_if_absent`; AlreadyExists counts as present without another HEAD, since only a take writes that key and the key fixes the bytes. No plain PUT and no overwrite, so an earlier record's bytes never change.
  - The writer's keys stay free. An ebs reader resolves its `OnDisks` locations to them (frozen.rs), so no object may appear there.
  - The record names each file by its range of its compact blob, in the `Packed` form. Compact names are one key part in a term container, so the janitor judges and pins them like any term blob.
- **Rejected (a): zero filler at the writer's key** (reviewer B). It keeps dedupe without splitting, but it puts objects at keys live ebs readers resolve, it makes zeroed headers, and replacing a shorter object is a HEAD-then-PUT race with no If-Match.
- **Refusals change.** The "header length mismatch" refusal is gone. Instead, files that overlap within one compact blob's part are refused with 501 before any PUT (a segment file and a commit point land in separate compact blobs, so they are not compared).
- **Collected by the janitor (AC-11, 2026-12-14, two design reviews agreed on (a)).** The sweep skipped the live term, and an ebs shard's term changes only on takeover, so a deleted snapshot's compact blobs stayed. Now the sweep judges compact names (`<stem>~<32 lowercase hex>.seg`, one key part; no writer makes a `~` name) in every term, the live one included, by the usual rules: unreferenced, unpinned (a snapshot naming the incarnation holds the shard whole), two sightings under pin reads in order, aged. Rejected: (b) the snapshot delete removes its blobs (it cannot see an in-progress take's reuse, reads every record, misses crashed takes); (c) leave it (unbounded leak).
  - **Fence.** Dedupe makes a take reuse a blob a deleted snapshot left, so a sweep under pins read before the take's marker could delete a blob the new record names. The janitor deletes a compact blob only within `COMPACT_FENCE_MILLIS` (10 s) of its pin read, checked right before the delete; reused (cached) pins older than that wait for a fresh read. A take that found compact blobs present looks for them again `COMPACT_RECHECK_MILLIS` (20 s) after its marker, and puts a missing one again from the holders before the record is written. Cost: a HEAD again a blob found present, and the take waits out the rest of 20 s.
  - **Quiet shards.** The pass remembers which of its shards the last fresh pin read found a snapshot naming. A shard a later fresh read finds let go forgets its swept commit and is swept again, so its blobs go with no new commit; a shard still named costs nothing more (a quiet index stays at zero requests). A node whose shards are all swept and quiet reads no pins, so there the blobs go at the shard's next commit or the next pass that reads pins.

## Slices

- **S1a (`oss-meta`).**
  - An `OnDisksSource` seam that reads a range of a named shard's file from named nodes.
  - `SnapshotTaker` uploads each shard's blobs as above (HEAD, header, ranges, checks, PUT), rewrites locations to `Packed`, and captures again on a lost commit.
  - The refusals, and budget rows over a fake source on the emulator.
- **S1b (node).**
  - The source over the named-peers copy, seeded from the manifest's holders and writer, on the copy lane.
  - The two settings, and the route wiring.
  - A booted take and restore with no segment object in the bucket before the take.
- **S2:** stock export from holders.
- **Later:** multipart uploads, takes off the request thread, and restore into `ebs`.

## As built

- **S1a** (`crates/meta/src/snapshot_on_disks.rs`, `snapshot_on_disks/body.rs`, `snapshot_on_disks/layout.rs`): `PeerRanges` seam; `blobs_of` splits a commit's non-empty `OnDisks` files by writer's blob and commit point into compact blobs (amendment above) and refuses overlapping files; `OnDisksUpload::ensure` HEADs each compact blob (another length is Corrupt), refuses past one PUT or the take's bound before the shard's first PUT, then pulls each missing blob through `BlobBody` (header, then each file's range of the writer's blob from the source, `RunCheck` on the files) into one `create_if_absent`; `SnapshotTaker::capture_shard_on_disks` reads the register again on a lost range, at most `CAPTURE_TRIES` (3); `bucketed_capture` names each file's range of its compact blob in the `Packed` form. `describe_with(.., on_disks)` takes an `ebs` index only when asked.
- **S1b** (node): settings `serverless.snapshots.take.ebs.enabled` and `.max_upload_bytes` (`snapshot_ebs_setting.rs`, dynamic, followed through `PluginGates.snapshot_ebs`); `LocalCopies` is the `PeerRanges` (`local_copy/snapshot_peers.rs`, the holders' dial, 10 min a blob), set at boot beside the hold dial; the take route reserves two 1 MiB buffers when an `ebs` index is named, refuses 501 on a node with no local copies, and maps the errors (Unsupported 501, Lost 503, holders busy or timed out 503 no_shard_available, Corrupt 500).
- **S2** (`crates/meta/src/snapshot_on_disks/export.rs`, `crates/node/src/stock_export_route.rs`): a take into a stock repository describes an `ebs` index under the same take switch, refuses 501 on a node with no local copies, reads each shard's commit with the holders it names (`capture_shard_held`, one GET), and copies each file from the holders through the export's own checks (`export_shard_from_holders`, the bucket path's `export_shard_from` over per-file sources). The holders are asked once a file, so the 10-minute peer deadline is a file's, and files are capped at one stored object. Nothing is put in the bucket. A holders' read that failed (no longer held, busy, past its deadline) is told apart from the target's and answers 503 no_shard_available_action_exception: the export does not capture again (a retried take reads the newest commit). The exported index settings keep `index.serverless.storage.mode`; how stock OpenSearch treats that setting on restore is not checked here.
- **Deviation:** the take does not also require `serverless.storage.ebs.enabled`. That switch turned off refuses only new ebs indices while existing ones are served, and their backups should keep working then. The take switch alone gates it. Stock export refused `ebs` until S2 (below). The restore's 501 names the `index_settings` override.

## Acceptance criteria

- AC-1: with `serverless.snapshots.take.ebs.enabled` off, a take naming an `ebs` index answers 501 and makes no request beyond today's (row unchanged).
- AC-2: budget rows, all exact.
  - `snapshot.take_ebs.requests`: one shard with k blobs costs the one-shard row plus 2k.
  - `snapshot.take_ebs_again.requests`: a repeat with no new commit costs the row plus k HEADs, with no segment PUT and no peer read.
  - One new segment adds one PUT.
- AC-3: each recorded file with bytes parses as `Packed`, resolves to a compact blob that is not the writer's key, and reads there the bytes the writer laid out for it. A take after a later commit puts only the new segment's and the commit point's blobs, and the earlier record still reads its bytes.
- AC-4: each of these is refused with 501 before any PUT, one test each:
  - a blob over the limit;
  - a total over `max_upload_bytes`;
  - no peer source;
  - overlapping files of one blob.
- AC-5: a range with a bad footer CRC or the wrong length fails the take, and nothing is PUT for that blob.
- AC-6: losing the captured commit's holders gives a record naming a newer commit. Three losses give 503, with the name released and the marker deleted.
- AC-7: with the Nth HEAD or PUT failing, the take aborts with the original error. A retry PUTs only the missing blobs.
- AC-8: the janitor keeps the uploaded blobs while the snapshot exists, past a merge and past a takeover. After the snapshot is deleted, it collects the older-term ones.
- AC-9: booted.
  - The bucket holds no segment object before the take, and exactly the captured blobs after it.
  - A restore without an override is 501, and its message names the override.
  - A restore with `index_settings` `index.serverless.storage.mode: hybrid` serves the source's documents after the source index is deleted.
- AC-10: a take of an `ebs` index into a stock repository reads every file from the holders the commit names and writes each whole, with no PUT in the bucket. It answers 501 with the take switch off or no holders' source, and 503 when the holders no longer serve the commit.
- AC-11: the janitor deletes a compact blob in any term, the live one included, after the usual two sightings once no snapshot names the incarnation, and only within the fence of its pin read; a writer's blob in the live term is never judged; a take that found a compact blob present looks for it again after the fence and puts it back if it was deleted.
