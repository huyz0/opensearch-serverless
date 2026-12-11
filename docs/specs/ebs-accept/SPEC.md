# Accepting `ebs` indices: the EBS-only data path

Status: decided 2026-12-11 after two independent design reviews and a tie-break on two points (see Decision and Design reviews).

## Serves

[ADR 0900](../../adr/0900-ebs-mode-with-pluggable-state-shard-copy-and-log-durability.md) and [ebs-opt-in](../ebs-opt-in/SPEC.md) O3 (which refuses `index.serverless.storage.mode: ebs` with 501 until the quorum log and EBS-only repair exist) and O9 (the slice that lifts O3 must fail closed for older readers and check that every node is Rust). It also carries the conditions earlier specs left for this slice:
- [ebs-plugin-state](../ebs-plugin-state/SPEC.md) P5: a CCR follow of an `ebs` leader is refused with 501;
- [ebs-cost-meter](../ebs-cost-meter/SPEC.md): a snapshot take or export of an `ebs` index is refused with 501 until snapshots from node disks exist;
- [ebs-opt-in](../ebs-opt-in/SPEC.md) O7, O8 and its recorded risks: `copies.min` at least 2 on an `ebs` index, `ebs` refused in shared buckets, the copy-first walk before a holder sheds an `ebs` shard, `object_store_keeps_commits` read per index.

Huy (2026-12-08): EBS-only is an opt-in mode per index; hybrid stays the default; measure before changing any default.

## Where things stand (facts, with code)

- The quorum write log (ADR 0901) is built and an `ebs` index is already routed to it (`write_log::quorum_logged` via `off_hybrid`); its copy gate already resolves to enforce (`descriptor_routes.rs`). A create or restore naming `ebs` answers 501 (`create_settings.rs`, `restore_settings.rs`); a template may carry the key and is refused at the create it feeds.
- Every commit still uploads its segments to the object store: `ShardPublisher::publish_once` puts whole files, per-shard segment blobs and node packs (`writer/src/publish/upload.rs`, `packed.rs`), then the gate confirms copies, then the commit register (the manifest, in the bucket) is swapped (`publish/gate.rs`). No index skips the upload.
- Holders fill copies from the object store through `RelayCopier`, or from a same-zone peer first with `serverless.copies.peer_reads: copies` (`local_copy/peers.rs`). Nothing copies from the writer: `peer_candidates` excludes the writer node, and the writer does not keep its own new blobs locally (`local_first.rs`).
- Readers: local extent, then a same-zone peer (read-through, off by default), then the object store. There is no shard fan-out to holders (ebs-holder-routing H1 deferred it to this slice).
- `object_store_keeps_commits()` is node-wide and always `true`; the repair walk's gate copy hard-codes `WriterCopy::Regional` and runs only in hybrid; the walk gives up on old lines and clears unnamed ones.
- The index descriptor is JSON with no format version; readers skip unknown fields and an older Rust rewrite drops unknown top-level fields. The lease carries `version: "oss-rust/<crate version>"`; a Java node writes no such prefix; leases over 2 KiB are refused.
- No CCR follow route exists yet (`crates/replication` reads a leader's name record and drops its settings).
- The state role thread (2026-12-11): blob-backed shard heads and commit registers are fine for a first accepted `ebs` slice; moving them to the group is a later step. So an `ebs` index's registers (heads, commit, catalog) stay in the bucket here.

## Options for review

**E1. How `ebs` becomes accepted while the data path is built.**
- (a) Accept now with segments still uploaded: `ebs` means quorum log + enforce + floors, and a later slice stops the upload. Durability is never lower than hybrid, but an `ebs` index created now changes meaning later (ebs-opt-in rejected a mode that reads `ebs` and behaves otherwise).
- (b) A static experimental cluster switch, `serverless.storage.ebs.enabled` (default `false`, read at start). With it off, `ebs` stays 501 as today. With it on, `ebs` is accepted and gets each EBS-only piece as it lands, under tests; descriptors created under it are marked experimental. The default turns on only after the whole path is built and measured (AC list).
- (c) Keep 501 until every slice below is built, testing each piece only below the route.

**E2. Failing closed for an older reader (O9).**
- (a) A required descriptor field that older readers mis-parse on purpose (a type change): fragile, and a Java rewrite still drops it.
- (b) A new top-level `format` field (`2`) written only on `ebs` descriptors, with every reader in this build refusing a record whose `format` it does not know; older Rust builds and the Java shell still skip it, so this alone protects only from now on.
- (c) (b) plus the all-Rust check of E3 at create, restore and every writer and reader open of an `ebs` shard, so a node that would skip the field is never live while an `ebs` index is served.

**E3. Knowing every node is Rust and new enough.**
- (a) Parse the lease `version` (`oss-rust/<semver>`) and require every live lease at or above the build that accepts `ebs`.
- (b) A capability word in the lease (`caps: ebs`), written by builds that serve `ebs`; Java and older Rust leases lack it. Checked from the leases already read, no extra request.
- (c) Both: the capability decides, the version is shown in the refusal.

**E4. How holders get a commit's bytes without the object store.**
- (a) The writer keeps each new blob in its own local copies (write-through into `FsStore`, pinned as the writer's set) and serves it on the existing `blob_read` action; holders copy from the writer, then from other holders. The writer's own copy counts (`WriterCopy::Node`).
- (b) The writer streams the bytes to each asked holder inside the confirm exchange: one cross-AZ transfer per holder, no holder-side GET, but the confirm frame and lane change shape and a retry resends.
- (c) Keep uploading as a staging area and delete after copies confirm: saves storage only, keeps every PUT and GET (the bill this mode removes).

**E5. Where a search node without a copy reads.**
- (a) Route the shard's search to a node holding a confirmed copy (shard fan-out, ebs-holder-routing H1 (a)).
- (b) Read-through from any holder, every zone, with no object-store fallback (fails when none answers).
- (c) (b) first, (a) later once measured.

**E6. Repair and drain without the object store.**
- (a) The repair walk runs for `ebs` indices with `WriterCopy::Absent`/`Node`, never gives up and never clears an unnamed line of an `ebs` index; holders copy from surviving holders in any zone (same zone first). Drain uses `regional` from the index's mode, not the node.
- (b) As (a), but a lost copy with no surviving holder marks the index red and refuses writes until an operator acts.

**E7. Disk pressure and GC for `ebs` shards.** The disk-shed walk never drops an `ebs` shard's set without first confirming a copy elsewhere (copy-first walk), and node GC releases a deleted `ebs` index's sets on the existing delete signal.

## Decision

Both reviews agreed on E2 to E7 and on E1 (b) made persisted; a tie-break settled the two points they split on.

- **E1: (b), as a persisted dynamic cluster setting** `serverless.storage.ebs.enabled` (default `false`), not a value each node reads at start, so nodes never disagree. While `false`, a create, restore or template naming `ebs` is 501 as today. Turning it on is refused while any live lease lacks the E3 capability. Turning it off only refuses new `ebs` indices; existing ones keep being served (tie-break X: an off switch must close the door without destroying data), and health reports how many `ebs` indices exist while it is off.
- **E2: (c), plus two more markers.** `storage.mode` in the settings decides the mode; it survives any descriptor rewrite because settings are kept as raw bytes. The top-level `format: 2` is a tripwire only. A manifest naming an `ebs` segment uses a new `FileLocation` form that Java's and older Rust's location parsers refuse, so any reader that opens the bytes fails closed, and the read path tells "not in the bucket by design" from "missing". The pin logs of `ebs` sets use a form older builds refuse, so a rolled-back binary on the same disk cannot shed or clear them.
- **E3: (c).** A capability list in the lease (`caps`, holding `ebs`) decides; the version only appears in the refusal. Read from leases already read; no request.
- **E4: (a).** The writer keeps each new blob of an `ebs` index in its own local copies, fsynced, pinned against eviction, shed and GC, and written to its own holdings record before it counts as `WriterCopy::Node` (ADR 0900's "records before it counts"); a writer restarting in place takes the set back. Holders copy from the writer first (`peer_candidates` stops excluding it for `ebs`), then other holders, same zone first then any zone. `ebs` shards are kept out of node packs.
- **Copy count (tie-break P):** the writer's recorded copy counts toward `copies.min`, as ADR 0900 section 4 says ("the writer included"). With `min_zones` 2 a loss needs failures in two zones inside the repair window, the same exposure as stock with one replica. An index wanting more sets `copies.min: 3`. AC-9 records the measured repair time as that window; if it is too long, the `ebs` default rises as a measured setting, never by changing what the count means.
- **E5: (c).** Read-through from any holder (same zone first), then a typed retryable error when none answers; never an object-store fallback (404 GETs cost and fail). Cross-AZ read bytes per query are metered before shard fan-out is decided.
- **E6: (b), narrowed.** The repair walk runs for `ebs` indices with the writer's copy read from the index mode (`gate_copy.rs` and the drain's `regional` stop being node-wide), never gives up and never clears an `ebs` line, retries with backoff and shows in health. Only when a file the current commit names has no confirmed copy anywhere does the index go red and refuse writes.
- **E7: agreed and widened:** copy-first before shedding an `ebs` set; free disk only on a confirmed `Gone`; delete the descriptor first, then release sets and trim the deleted index's log runs; GC the writer's blobs of commits that were never published; release superseded files only after the newer commit is published and confirmed; the drain's last reconcile includes the writer's own sets.
- **Added by the reviews:**
  - a bound on a node's unpublished quorum-log span: past it, writes to that node's `ebs` shards are refused with 429 and health says why (one short gate otherwise pins trimming for every shard on the node);
  - a successor writer opens, replays and merges from holders (it has none of the base commit's files);
  - lowering `min_zones` or `copies.max` under a live `ebs` index is refused;
  - every route that reads an index's bytes refuses an `ebs` index with 501 until it has a path: snapshot take and export, `_clone`/`_split`/`_shrink`, reindex from a remote, and a CCR leader;
  - ADR 0901's model check of seal and recovery is a prerequisite of the last slice (done: docs/model/quorum-log, the wedge fix);
  - no way back from `ebs` to hybrid is built here; a reindex is the documented path.
- **Registers stay in the bucket** for `ebs` indices (heads, commit, catalog): the state role thread agreed (2026-12-11) that a first accepted slice needs no group.

## Slices

Each slice is safe alone: the bucket keeps a full copy until EA-vii, and the gate stops counting it from EA-ii.

- EA-i: the switch, E2 descriptor marker, E3 capability, 501s for routes that read bytes, `copies.min` floor 2, bucket and shape-cut refusals, health count.
- EA-ii: writer-kept blobs in its holdings record, holders copy from the writer, no node packs for `ebs`, the gate counts no bucket copy for `ebs`; uploads continue. Holders make no object-store GET for `ebs` copies (meter).
- EA-iii: successor writer open, replay and merges from holders.
- EA-iv: reads (E5).
- EA-v: repair and drain (E6).
- EA-vi: shed, GC, delete, superseded release, the unpublished-span bound, pin-log marker.
- EA-vii: stop the upload, with the manifest location form; AC-5.
- EA-viii: end-to-end crash and zone-loss tests with no segment object in the bucket, measurements; the switch's default is decided from them.

## As built

- **EA-i-a:** `serverless.storage.ebs.enabled` (persisted, followed from the cluster register like the plugin switches); lease `caps` (`oss_format::Caps`, written by this build as `["ebs"]`, read leniently, Java and older leases have none); descriptor `format` (`EBS_FORMAT` 2 on an `ebs` index, both descriptor parsers refuse an unknown one, never written for a plain index); a create of an `ebs` index checks the switch and the leases the dead-log pass last saw (`crate::ebs_accept`; none seen yet refuses), else 501 with the reason. A create also refuses `ebs` on a fleet that writes no quorum log (an `ebs` index is quorum-logged, and no writer could open it), a lease names `ebs` only where its node writes the quorum log, and a one-shard `ebs` index never joins a shared bucket (joining is permanent; set `index.serverless.bucket: off`). Deviations: a restore into `ebs` stays 501 until a restore places segments on holders (EA-vii). Left to EA-i-b: the writer-open check, the 501s for routes that read an index's bytes (until then a snapshot take of an `ebs` index runs, and still finds every segment in the bucket), the `copies.min` floor, the shape-cut refusal, the health count, and refusing the switch while an old lease is live. The leases are as fresh as the dead-log pass (`OSS_JANITOR_EVERY_MS`, 60 s), so a node joining in that window is not caught until the next pass (the writer-open check reads the same members).

- **EA-i-b:** an index is on node disks when its record carries `format: 2` or its settings name a storage mode other than `hybrid` (`oss_format::on_node_disks`; damaged settings that name the key count, so it fails closed). Snapshot take and stock export of such an index answer 501 before any shard is read (`CaptureError::OnNodeDisks`); `RemoteStore` refuses such a leader (`RemoteError::OnNodeDisks`). An `ebs` index takes its own `copies.min`, 2 unless set and never under 2, never the cluster's `serverless.copies.min` (the gate, the writer's rule and the drain read the same count), and a create or `PUT _settings` setting it under 2 is 400, refused for every named index before the first write. Deviations: clone, split and shrink have no route, and reindex from a remote reads through search, so neither needs a refusal; an `ebs` index's count does not follow later changes of the cluster's count; the count is still capped by `serverless.copies.max`, so a create under a cap already below 2 runs at the cap until the shape-cut refusal lands; three helpers still judge "off hybrid" with different rules for damaged settings (`oss_format::off_hybrid`, the node's copy-gate and quorum-log readers), unreachable while the mode is set only at create, folded into one in EA-i-d. Left to EA-i-c: the writer-open check, the shape-cut refusal (and an `ebs` create under a low cap), the health count, and refusing the switch while an old lease is live.
- **EA-i-c:** a new head of a shard of an index on node disks is not taken while a member the lease thread last saw does not name `ebs` in its `caps` (in the writer's open, after the copy-gate check, the descriptor read and the look for a head still this node's, before a transfer is asked or a head taken); a prepare for a hand-over is refused under the same condition, from the index cache, so the old holder keeps serving (a quorum-logged `hybrid` index is refused too: a move is optional). A shard open here already, or whose head still names this node (one waking from sleep), keeps serving. Turning `serverless.storage.ebs.enabled` on is refused with 400 under the same condition; turning it off is always taken (`LiveLeases::lacking_ebs`, shared with the create check). Before the lease thread's first pass after a start (up to `OSS_JANITOR_EVERY_MS`) the members are unknown: the switch and new heads are not refused then; creates are. Left to EA-i-d: the shape-cut refusal (and an `ebs` create under a low cap), the health count, one "off hybrid" helper, and `LiveLeases` in a module of its own.
- **EA-i-d:** the register, as an update naming `serverless.storage.ebs.enabled`, `serverless.copies.max`, `serverless.copies.min_zones` or an awareness setting leaves it, never holds the switch on under a shape whose cap or zones are under 2, read as the copy gates read it (forced awareness values stand in for `min_zones`): 400, judged in the attempt that writes it, so either order is refused. The cap would cut an `ebs` index's floor, and its two copies could share a zone. An `ebs` create needs the switch on, so it never runs under a cut. The stored mode is judged one way everywhere (`oss_format::off_hybrid`: a null names no mode, damaged settings count when they name the key): the copy gate enforces for a record on node disks by its format too, restore refuses by the same rule, and the quorum-log reader adds its own fail-closed rule for any damaged settings. `LiveLeases` has a module of its own. Deviations: with the switch off a cut is taken, and existing `ebs` indices run under it until the switch is turned on again (which needs the cut undone); the health count of `ebs` indices waits for the repair walk (EA-v), which reads the holdings records it already walks, because counting them now would need a LIST of the catalog on every health call; nested settings over the parser's bound are judged by a byte search for the flat key (stored settings are flat).
- **EA-ii-a:** `oss_blob::copy::RangeSource` (a ranged read of a blob key; every store is one) and `RelayCopier::from_source`, a copier with the relay's pace, footer checks, synced create and extents index over a borrowed source. `GateCommit.source` carries the publisher's `OwnFiles`: the commit's files the register does not hold yet, by blob key and offset, read from its directory in chunks no larger than the caller's buffer; a range that is not whole files laid end to end is `NotFound`. A staged commit's flush carries none. Nothing reads it yet (EA-ii-b).

- **EA-ii-b:** `IndexInfo.on_disks` (`oss_format::on_node_disks`); the writer's gates read it from the index cache (`CopyGates::set_index_on_disks`). For a shard on node disks the gate first keeps the writer's own copy through `OwnKeep` (the node's `Holder::keep_own`, installed once the holdings record is reconciled): `CopyFiles::copy_from` over `GateCommit.source` with the holder's own unpaced copier (it reads the writer's directory and sends nothing), pinned and fsynced, then the shard recorded, refusing only when not self-valid (a draining writer still keeps). No keeper, no source or a failed keep is `Short` with no holder asked (`own_refused`); `ready()` is false until the keeper is installed; such a shard never stages (`CopyGate::keeps_own`). Own copies are not counted as the holder's fetches. A shard's gate learns it is on node disks at open (the descriptor's mode, `ShardGate::opened_on_disks`) or from the index cache, and once known it stays so: a cache miss never makes it hybrid. A file the writer's directory does not hold (a base it never kept: a new writer of the shard, or one kept before this slice) is read from the object store while uploads continue (until EA-iii/EA-vii; counted in `LocalCopies::own_from_bucket`); `OwnFiles` refuses a range before any byte is streamed so that fallback is clean. A writer with no local copies says so at boot. The writer sends itself the whole list (increments and self-release are EA-ii-d).

- **EA-ii-c1:** `CopyConfirmRequest.sources` (flag 32, at most `MAX_CONFIRM_SOURCES` 8 ids of at most `MAX_CONFIRM_SOURCE_BYTES` 64, refused with a release or empty) and `Refusal::NoPeerCopy` (code 10). The gate of a shard on node disks names its sources (`copy_gate/sources.rs`: this node, then the holders it remembers confirming this commit or an earlier one whose same process is live, newest first, never the holder asked); with none it does not ask (`Answer::NoSource`). `NoPeerCopy` substitutes another holder without cooling this one (`no_source`). A malformed answer to a request naming sources is a refusal, never a re-send without flags or an older mark. Holders still copy a flagged ask from the object store until EA-ii-c2.
- **EA-ii-c2:** a holder copies a flagged ask from the named nodes only (`local_copy/peer_hold.rs` `NamedPeers`, a `RangeSource` for the holder's class copier): same-zone sources first, otherwise the asker's order; one blob read of at most 1 MiB a call, carried on by the next source from the same byte; a source answering without the bytes, or busy (`Throttled`), is a miss for that range only; one that fails or breaks the read protocol (more bytes than asked, an answer ending before the start) is not asked again by this ask; a repeated id is asked once; a failure writing here is never retried on another source. A run no source holds is `CopyFailure::NoSource`, refused `NoPeerCopy`, with no object-store request. The node dials sources through its blob-read transport with a 2 s deadline a call (`boot/copy_confirm/peer_reads.rs` `hold_dial`/`source_zone`: only nodes whose lease is neither revoked nor expired, never itself, same zone only when both leases name it). Peer copies do not count as holder fetches; `LocalCopies::peer_hold` counts calls, bytes, misses and exhausted ranges (shown in stats with EA-ii-c3). A copier with no dial installed refuses.

## EA-ii design (2026-12-11, two reviews, agreed)

How the writer keeps its own copy with no object-store GET. Options put to two independent reviewers: (A) ask its own holder in-process, copying back from S3; (B) ask its own holder in-process, copying from the publisher's Directory through a read-only source carried on `GateCommit`; (C) tee each blob into the local extents during the upload, then pin and record at the gate.

- Both chose (B). (A) spends a GET per run on every commit and has nothing to read at EA-vii. (C) writes extents before any pin names them (`worker::settle` and eviction delete unnamed ones), must follow the upload's fresh-name fallback, must outlive a short round unpinned, and duplicates the pin, fsync, record order that the holder path already has.
- The source crosses the crate line as an `oss-blob` type (a ranged read over a blob key), implemented by `oss-writer` over the `Directory` and the commit's fresh entries; `RelayCopier`'s per-run copy (footer checks, synced create, extents) runs over any such borrowed source. `flush_staged` carries no source (no directory in hand): a short commit's extents were kept when it was first asked, so its flush only pins them again under the new key, but a staged commit was never asked, so an `ebs` shard does not stage (EA-ii-b turns staging off for it); a missing extent with no source is a typed refusal, never a bucket read.
- A failed self-keep refuses the publish (`Short`, no holder asked), never counts `WriterCopy::Absent`: holders copy from the writer, so `Absent` could only be met from the bucket, and it would change what tie-break P's count means. `ready()` answers not-ready for an `ebs` shard on a writer with no local copies or holdings record yet.
- The self-keep runs, record included, before round 0 of the holder asks (a holder asking the writer first would remember a miss for 60 s and fall back to the bucket).
- Notes taken: the writer releases its own superseded sets after an applied swap; it sends itself only the files past its last own set; its sets share the 70% pin share (metered; `NoRoom` refuses its publish and shows in health); a draining writer still keeps its own copy (the drain hands its shards off, it does not stop publishing); the self-copy gets its own pace class. Holders' confirm path copies from peers (writer first, then any zone) for `ebs`, with no bucket fallback (a typed refusal), which today it does not do at all.
- Sub-slices: EA-ii-a the borrowed-source copy and the writer's Directory source on `GateCommit`; EA-ii-b the node's self-keep and the gate counting `Node` only after it; EA-ii-c holders copy from peers with no bucket fallback for `ebs`, and AC-6's meter; EA-ii-d no node packs for `ebs`, the writer's increments, self-release.

## EA-ii-c design (2026-12-11, two reviews, agreed)

How a holder copies an `ebs` commit with no object-store GET. Put to two independent reviewers: D1 how the holder knows (a wire flag from the asker, or its own index cache); D2 whom it copies from; D3 the answer when no source holds a run; D4 pace and lane; D5 a switch.

- D1 (a), both: the request carries an ordered list of source node ids under a new flag that means "copy from these, never the object store". Only the asker knows the mode for sure; a holder's cache miss would read as hybrid and GET from the bucket unseen. The writer checks the bounds before sending: at most 8 ids of at most 64 bytes, still inside the 64 KiB call with 256 files. The flag is refused with a release. A holder that refuses the flag as malformed is refused: the gate does not re-send it without flags and does not note the process as older. Builds since EA-i-a carry the `ebs` cap without the flag, so this fails closed.
- D2 (a) widened, both: the asker names the sources. On a publish that is the writer, then the holders the gate remembers confirming this key or its base. On a drain or repair ask it is the asking node, which holds the sets, then known holders. The holder drops itself from the list and tries same-zone sources first, then the rest, which cuts cross-zone bytes and covers a writer that dies mid-ask. `FleetPeers` is not used: its candidates are ranking guesses, it is off unless `peer_reads` is on, it keeps to its own zone, and its miss memory (60 s per shard, 300 s per peer) would blacklist the writer.
- D3 (a), both: a typed refusal `NoPeerCopy`, sent only in answer to a flagged ask. The gate substitutes another holder but does not cool this one, since the fault is the source's. It is counted apart, so health can show that the sources are unreachable.
- D4 (a) on the holder, both: the publish and bulk pace classes are kept over `RelayCopier::from_source`, and the source is a new module (not `PeerReads`/`Watched`):
  - its misses are scoped to one ask;
  - it reads across a source's extent ends (`PeerBlobStore` answers a range held only in part as not found), falling back to one file at a time;
  - it reads chunks of up to `MAX_BLOB_READ_BYTES`;
  - each call's deadline comes from the ask's remaining time, retrying Throttled within it;
  - Busy, NotFound or Unavailable moves to the next source for that run only;
  - a run whose source dies mid-stream is dropped and copied whole from the next;
  - the bucket is never reachable from it.
  On the serving side, confirm-sourced reads take their own `blob_read` lane through a request header, as bulk asks do, never the confirm lane (no cross-node deadlock).
- D5, both: always on for `ebs`, no setting. The `ebs` mode is the switch.
- Risks taken to later slices:
  - a failed peer copy leaves pins behind, so EA-v counts a holder only with a complete set;
  - scrub repair still GETs from the bucket for `ebs` pins, so EA-v/vi need a per-held-shard on-disks marker plus sources;
  - copy cost moves from requests to cross-zone bytes, which needs a meter;
  - the holder should check the ask's deadline between runs;
  - a repair ask (`ebs_repair/gate_copy.rs` through `ShardGate::keep`) names the repairing node first, though it may hold nothing: EA-v gives repair real sources.
- Sub-slices:
  - EA-ii-c1: the wire (sources flag, `NoPeerCopy`), and the gate sending sources and handling the refusal.
  - EA-ii-c2: the holder's peer source module and peer counters.
  - EA-ii-c3: the serving lane, the between-run deadline, and the AC-6 boot test (bucket meter, no holder GET).

## Acceptance criteria

- AC-1: With the switch off, `ebs` stays 501 at create, restore and through a template (existing tests unchanged). With it on, a create with `ebs` succeeds, reads back, and its descriptor carries `format: 2`; turning it off refuses new `ebs` creates and keeps serving existing ones; turning it on with a live lease lacking `ebs` in `caps` is refused.
- AC-2: A reader of this build refuses a descriptor whose `format` it does not know (unit test); a create, restore, or writer open of an `ebs` index refuses while any live lease lacks the capability (booted test with a planted lease).
- AC-3: Snapshot take, stock export, clone, split, shrink and reindex from a remote naming an `ebs` index answer 501 and read nothing; a CCR leader descriptor whose settings name `ebs` is refused with 501 (`RemoteStore` test).
- AC-4: `index.serverless.copies.min: 1` on an `ebs` index is refused at create and on a `PUT`; `ebs` into a shared bucket is refused; lowering `serverless.copies.min_zones` or `serverless.copies.max` below what a live `ebs` index needs is refused.
- AC-5 (EA-vii): an `ebs` index's publish makes no object-store PUT or GET for segment bytes (request meter), and the commit is published only after the gate confirms copies, the writer's recorded copy included.
- AC-6 (EA-ii): a holder's copies of an `ebs` commit make no object-store GET; the writer's copy is in its holdings record before the gate counts it (test with a planted crash between).
- AC-7 (EA-iii..vi): writer takeover, reads, repair after a node loss, drain and disk shed of an `ebs` index work with no segment object in the bucket; repair never gives up on an `ebs` line; a node past the unpublished-span bound answers 429 for `ebs` writes.
- AC-8 (EA-vi): a rolled-back pin-log reader refuses an `ebs` set's log (unit test on the format).
- AC-9 (EA-viii): a zone loss under writes loses no acknowledged document; repair time after a node loss is measured and recorded (provisional) as the double-failure window.

## Design reviews

- Review A and review B (2026-12-11), each briefed with the draft and the code, not a proposal. Both: E1 (b) but persisted; E2 (c) (A added the manifest location form, B the disk-side pin-log form); E3 (c) as a list; E4 (a) with the writer's copy fsynced, pinned and recorded before it counts (A found today's `WriterCopy::Node` count is safe only because the bucket holds the bytes); E5 (c) with a typed error and no bucket fallback; E6 (b), B narrowed to files the current commit names; E7 agreed plus GC of unpublished writer blobs. Both rejected the slice order (stopping the upload before reads, repair and shed exist) and proposed the order above; A added writer takeover from holders, packs, the log bound, deletes, shape cuts and byte-reading routes; B added rollback on disk, the model-check prerequisite and merge metering.
- They split on the switch going off (A: refuse while `ebs` indices exist; B: only refuse new ones) and on whether the writer counts toward `copies.min` (B: no, trim only after `copies.min` holders other than the writer). Tie-break C chose "only refuse new ones" (an off switch must not require deleting data) and "the writer counts" (ADR 0900 section 4; with two zones it equals stock's one replica; `copies.min: 3` exists for more; Q would make "min 2" mean 3).
