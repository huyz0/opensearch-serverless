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
- **Concurrent takes of the same blob.** Both PUT identical immutable bytes. The only cost is the extra PUT.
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

B is the number of distinct non-empty `OnDisks` blobs a take's commits name, and N is their total bytes.

| Take | S3 requests | Peer reads | Cross-zone bytes |
|---|---|---|---|
| First | the hybrid take's requests, plus B HEADs and B PUTs, with no bucket GET of segment bytes | N / 1 MiB calls on the copy lane | at most N, and 0 when a same-zone holder serves every range |
| Repeated | B HEADs, plus one PUT for each blob new since the last take | only for those new blobs | at most the new blobs' bytes |

Requests scale with segments, not documents.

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

## Acceptance criteria

- AC-1: with `serverless.snapshots.take.ebs.enabled` off, a take naming an `ebs` index answers 501 and makes no request beyond today's (row unchanged).
- AC-2: budget rows, all exact.
  - `snapshot.take_ebs.requests`: one shard with k blobs costs the one-shard row plus 2k.
  - `snapshot.take_ebs_again.requests`: a repeat with no new commit costs the row plus k HEADs, with no segment PUT and no peer read.
  - One new segment adds one PUT.
- AC-3: each upload is byte-equal to the blob the writer placed: the header followed by the files in offset order. The record's locations parse as `Packed` and resolve to the uploaded keys.
- AC-4: each of these is refused with 501 before any PUT, one test each:
  - a blob over the limit;
  - a total over `max_upload_bytes`;
  - no peer source;
  - a header length mismatch.
- AC-5: a range with a bad footer CRC or the wrong length fails the take, and nothing is PUT for that blob.
- AC-6: losing the captured commit's holders gives a record naming a newer commit. Three losses give 503, with the name released and the marker deleted.
- AC-7: with the Nth HEAD or PUT failing, the take aborts with the original error. A retry PUTs only the missing blobs.
- AC-8: the janitor keeps the uploaded blobs while the snapshot exists, past a merge and past a takeover. After the snapshot is deleted, it collects the older-term ones.
- AC-9: booted.
  - The bucket holds no segment object before the take, and exactly the captured blobs after it.
  - A restore without an override is 501, and its message names the override.
  - A restore with `index_settings` `index.serverless.storage.mode: hybrid` serves the source's documents after the source index is deleted.
