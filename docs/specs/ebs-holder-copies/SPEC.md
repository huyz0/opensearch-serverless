# Fewer S3 requests for holders' copies

## Serves

[ADR 0900](../../adr/0900-ebs-mode-with-pluggable-state-shard-copy-and-log-durability.md), and the third item of the order decided after the [opt-in measurements](../ebs-opt-in/SPEC.md#what-the-measurements-say). The coordinator's ask was: S3 cost is one of Huy's top goals, so consider holders copying from a same-zone peer. [Extent checksums](../ebs-extent-checksums/SPEC.md), the prerequisite, are done.

## Where things stand

- Measured, provisional: a gated publish costs about 21 more S3 GETs than an ungated one (6 vs 27 fleet-wide, with one holder asked). The holder fills its copy of each new file from S3.
- A holder copies one extent per manifest entry, one ranged GET each, one after another inside the confirm request (`local_copy/held.rs` `copy_pinned`, one `Blob` per file). A small commit has 10 to 20 new files. A segment's files sit back to back after a header in one segment blob, or one part of a pack (each part has its own header, so two segments never touch). Files added to an older segment (deletions) go to a blob of their own (`writer/src/publish/upload.rs`, `packed.rs`). So most of those GETs read neighbouring bytes of the same blob, and each one is a first-byte wait on the gated publish path. (The first draft said one GET per pack; both reviews corrected it to one per segment blob or part.)
- A reader's own copies already join touching files into one run, one GET a run ([ebs-extent-checksums](../ebs-extent-checksums/SPEC.md), `plan_runs`), each file still checked.
- Holders are asked in parallel. For a new commit no other holder has the new files yet. Only the writer has them, in its own Lucene directory, before and after its upload (`writer/src/publish/upload.rs`). The writer serves no peer reads of them.
- Peer reads serve extents a node holds, on the `blob_read` lane ([ebs-peer-reads](../ebs-peer-reads/SPEC.md)). They are used by readers' copies, behind `serverless.copies.peer_reads` (default `off`), and only within the reader's own zone in the hybrid mode. A cross-zone transfer of a few hundred KiB costs more than the S3 GET it replaces.
- A holder that replaces a lost one (repair, drain, a new holder after a restart) copies a whole commit. Other holders of the shard have all those files.

## Options for review

- **O1, joining GETs.** A holder reads touching files of one blob with one ranged GET, then writes each file to its own local key (so pins, named sets, eviction and the extents index stay per file), checking each file's footer.
  - With no network change, this cuts a new commit's ~20 GETs to about one per blob.
  - It needs a copier that splits one stream into several staged creates.
- **O2, the writer serves its fresh files** to same-zone holders. This is a new handler on the writer that reads a published file from its directory by blob key and range, while the file exists.
  - It saves a same-zone holder's GETs entirely.
  - It adds writer CPU and network on the write path, a mapping from key to file that the writer must keep bounded, and a fallback when a merge deleted the file.
- **O3, peer-first for holders.** Before S3, a holder asks same-zone holders of the shard, the same candidates and miss windows readers use, behind `serverless.copies.peer_reads`.
  - It helps whole-commit copies (repair, drain, replacement), not a new commit's files, because no peer has them yet.
- **O4, order and switches.**
  - Build O1 first if it wins everywhere (fewer requests, the same bytes): no switch.
  - O3 behind the existing `serverless.copies.peer_reads: copies`, off by default until measured.
  - O2 later and only if, after O1, the remaining GETs still matter.

## Decisions

Two independent reviews agreed; no tie-break.
- **O1, built with no switch, as one local key per run.** That is the reader's own path, not a copier that splits one stream into per-file local files. Before copying, the holder drops the files of the set already on disk (each one checked as today). It joins the rest into runs of touching files of one blob (`plan_runs`), split at 16 MiB unless one file is larger. Each run takes one claim, one GET and one local key, with each file checked against its footer.
  - The rest already works on runs. `Extents::covering` returns the wider run, `on_disk` and `kept` accept it, `Named::uses` keeps a run while any named file in it is used, and `let_go`/`make_room` work on covering runs.
  - A segment's files die together on a merge, so a run lives as long as its files. Only the small `segments_N` that rides in the last segment's blob can keep a run a little longer.
  - Fewer requests and the same bytes, with fewer first-byte waits on the gated publish. It wins everywhere, so it has no switch.
  - Per-file local files were rejected. They would need several claims taken in order to avoid a deadlock, and several staged creates at once. They would also keep a reader's run and a holder's files on different keys, and a peer read of a reader's run stops at the end of a held extent.
- **O2, not built.** After O1 only a few GETs per publish are left. Serving or pushing the writer's fresh files would add writer CPU and network on the write path, plus a bounded map from key to file and a fallback for merged files, to save GETs for one same-zone holder at most. (A push inside the confirm request is the better form if it is ever needed.)
- **O3, deferred**, behind `serverless.copies.peer_reads: copies`, off. The copy rule spreads holders across zones, so a replacement rarely has a same-zone holder to copy from, and O1 already cuts a whole-commit copy to about one GET per segment blob.
- **Asking holders one after another, rejected.** It adds a whole copy time to every gated publish.

## As built

- `local_copy/held_runs.rs`: `runs` (`plan_runs` split at `MAX_RUN_BYTES`, 16 MiB) and `LocalCopies::not_on_disk`. `held.rs` `copy` copies each run with `copy_pinned`, which now takes a run and its files' lengths; `on_disk` became `pub(super)`.

## Acceptance criteria

- AC-1: A holder copying a commit of two segment blobs and a deletions blob makes one ranged GET per blob. Each run lands under one local key, covers each of its files (for this node's reads and the peer handler's allowlist), and is read from disk. The same commit again reads nothing. Unit test counting the emulator's requests.
- AC-2: A file already held splits the runs around it and is not read again (an increment over a base that holds the middle file). Unit test.
- AC-3: A corrupt file fails its whole run, leaves no file, and the confirmation fails (`CopyFailed`). Unit test (the holder test of [ebs-extent-checksums](../ebs-extent-checksums/SPEC.md), now one run).
- AC-4: Runs are split at 16 MiB unless one file is larger, and never join files of different blobs or across a gap. Unit test.
- AC-5: GETs per gated publish, measured again with `refresh_lag_and_gets_per_publish_under_each_mode`, are at most the ungated count plus 4, from about 21 more before. Numbers in VERIFIED.md.
- AC-7: A holder's runs cover the reader runs its own searches open, so it queues no reader copy of a shard it holds (before, its per-file extents covered no joined reader run and it copied the shard a second time). Booted test.
- AC-6: `cargo test -p oss-node --all-features --test ebs_copy_confirm_boot --test ebs_publish_after_copies_boot --test ebs_peer_reads_boot --test ebs_opt_in_boot --test ebs_confirm_timeout_boot --test ebs_drain_boot --test ebs_repair_boot` passes.

## S3 request budget

Fewer GETs per gated publish (O1), and none added anywhere.

## Risks

- Joined reads hold one GET open longer, at the holder's pace (bounded by the 16 MiB split).
- A corrupt byte costs the whole run again (at most 16 MiB unless one file is larger).
- A run claim does not exclude a copy of one of its files under that file's own key. That can only double the bytes on disk, never break the rule that claims go from an extent to a wider one.
- A file held under exactly its own extent while that copy is in flight is waited for (its claim) before the run is planned. A wider extent in flight is waited for too, in the on-disk check. Two copies of differing shapes that overlap without either covering the other (for example two concurrent confirmations planned before either landed) can still read the shared files twice and store them twice. That costs GETs and disk, never correctness. Not covered by a test (a race).
- `copied` in the copy stats now counts runs, not files, for a holder: the field counts extents copied, as documented.
- Reader runs have no 16 MiB split, so on a node that reads and holds a shard with a file over 16 MiB, a reader run spanning two holder runs is not covered and is copied again; a peer read past a holder run's end falls back to S3.

## Holder peer copies: deferred (decided 2026-12-08)

Option O3, re-examined after this slice shipped, with options A to D below. Nothing is built from it.

### Problem

Holders now read a commit with one GET a run of touching files ([ebs-holder-copies](../ebs-holder-copies/SPEC.md)). Gated publishes measured 8.3 GETs against 6.4 ungated (emulator, provisional), about 1.9 GETs a publish a holder at the default rule (2 copies, 2 zones: writer plus one holder, the holder in the other zone). Readers already copy from same-zone peers first ([ebs-peer-reads](../ebs-peer-reads/SPEC.md)): `local_copy/peers.rs` PeerReads, `peer_source.rs` FleetPeers (zones::same, zoneless = no peer read), now checksum-protected ([ebs-extent-checksums](../ebs-extent-checksums/SPEC.md)). Holders copy only from S3 (`local_copy/held.rs` copy_pinned, own RelayCopier + pace).

### Facts that bound the gain

- A holder's per-publish copy is of files the writer has just uploaded. Other holders of the same publish copy in parallel, so no peer holds them yet; only the writer has the bytes, and the writer does not keep its uploads in local copies today.
- At the default rule the only holder is in another zone from the writer. Cross-AZ transfer is about $0.01/GB each way; one S3 GET is $0.0004/1000. 1 MiB cross-AZ costs about as much as 50 GETs; a 16 MiB run about 800. Same-region S3 transfer is free. So for a cross-zone holder S3 is the cheaper source, by a wide margin, for any run over ~20 KB.
- Same-zone peers exist for a holder when copies >= 3, or zones = 1, or a substitute/drain/repair target lands in the writer's zone or another holder's zone.
- Whole copies (substitute after a timeout, NeedWhole, drain evacuation, restart) copy files older holders already have: here a same-zone peer can serve.
- Each GET of a 16 MiB run costs $0.0000004; a whole 1.8 GiB shard copy is ~115 GETs ($0.00005).

### Options

- A. Holder peer-first for every holder copy, same zone only, reusing PeerReads (candidates = holders the gate would ask + ranking, self dropped). Helps Whole copies and multi-copy rules; per-publish new files miss (NotFound, cached 60 s a (peer, shard)) unless the writer serves them.
- B. Writer serves its fresh uploads: the writer keeps each just-uploaded blob in its local copies (or a short-lived serve cache) and same-zone holders ask it first. Removes the per-publish GETs only for same-zone holders (none at the default rule); costs writer disk and a write of each blob locally.
- C. Writer pushes the bytes with the confirm request. Removes the GETs for every holder but moves bytes cross-AZ (more expensive than the GETs at default), grows the confirm message (fixed format: new action), and puts writer egress on the publish path.
- D. Defer: no holder peer reads now; move on to the remaining EBS plan (EBS-only repair walk with index names and per-index grace, disk weights, state role ADR, quorum log ADR). Revisit when EBS-only (no S3 copy) mode needs peers as the only source.

### Decision

D, deferred. Two independent reviews both picked it, so no tie-break was needed.

- At the default rule, `holders_to_ask_with` picks one holder for each missing zone first. With the writer counted (`WriterCopy::Node`), the only holder sits in the other zone. So A and B save nothing there, and C trades about 1.9 GETs for cross-AZ bytes. Cross-AZ is billed on both sides, about $0.02/GB, so that loses for any run over about 21 KB.
- A helps only whole copies, and those already cost little from S3: a whole 1.8 GiB copy is about 115 GETs. Its real gain is latency and availability, which matters most in EBS-only mode, where peers become the only source.
- The measurements agree. Observe with peer reads on measured 8.65 GETs a publish, against 8.55 with them off ([ebs-holder-copies VERIFIED](VERIFIED.md)).

### Corrections to the facts above (from the reviews)

- "copies >= 3" does not give a same-zone peer. The first picks go one per zone, so 3 copies over 3 zones still puts every holder in a different zone. A same-zone pair is certain only when copies exceed the fleet's zones, or when zones = 1.
- A `Whole` copy is sent whenever the gate has no memory of the holder's process (copy_gate/plan.rs). It includes the new commit's fresh files, which no peer has yet.
- Drain evacuation does not help either. A draining node loses the search role, so `ranked` and the search filter drop it, and it is the one node that holds the files.
- After a restart on its own disk, the pins are replayed and little is copied. After a restart on a fresh disk at (2, 2), there is no same-zone holder.
- A substitute's same-zone peer is usually the holder that just timed out. It is likely to fail, and then waits out the 300 s cooldown.
- B needs the writer as a peer candidate, but `peer_candidates` leaves the writer out on purpose. The writer's bytes are in its Lucene directory, not its local copies, so B would need a handler that maps blob ranges onto directory files.

### Constraints on a later narrowed A (the EBS-only slice)

- A persisted setting for holder peer reads, default off, separate from `serverless.copies.peer_reads`.
- Ask peers only for extents of commits older than the requested key. Fresh extents never cost a peer call.
- A holder's NotFound must never mark (peer, shard) for reader copies. Use a separate miss cache, or a miss only by the holder: today one NotFound blocks the node's reader copies of that shard for 60 s.
- A slow or failed peer adds at most `PEER_DEADLINE` plus a chunk to a run, and the run stays inside the confirm window ([ebs-confirm-timeout](../ebs-confirm-timeout/SPEC.md)).
- Same zone only, never across zones, and a node with no zone asks no peer.
- A drain target must be able to name the draining node as a candidate, whatever its roles.
- Checksum failures are blamed on the peer, then the run is read from another source. In EBS-only mode, with no S3, that means refuse rather than serve.
- Don't hold claims or pins open while waiting on a peer.
