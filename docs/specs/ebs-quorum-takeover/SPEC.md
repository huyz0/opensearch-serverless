# Quorum write log: takeover

Status: slice 3 of [ADR 0901](../../adr/0901-quorum-write-log-for-ebs-indices.md), Q6. Decided on 2026-12-09 after two design reviews (see Design reviews, which supersede T1 to T8 where they differ). The replica side is [ebs-quorum-log](../ebs-quorum-log/SPEC.md) (slice 1) and the writer side is [ebs-quorum-writer](../ebs-quorum-writer/SPEC.md) (slice 2, one append in flight). Creating an `ebs` index still answers 501.

## Problem

Today an `ebs` shard opens only on a writer that logged nothing of it, and its head is never taken over (2e-iii-a refuses: "its head names earlier writers"). An ended epoch makes the writer's quorum committer terminal until restart, and a restart cannot open a new epoch while the previous process's epoch is open in the register (`PreviousOpen`). So a crash, a restart, or one lost quorum leaves the node's `ebs` shards unwritable, and the acked records in the log are never replayed. Slice 3 makes the log's epochs closable by a successor (seal, recover, close), readable per shard up to the closed end, and replayed by the existing takeover path.

## What already exists

- **Replica** (`oss_quorum_log`): `seal(writer, epoch)` refuses appends at or below `epoch` from then on, durably, and answers `last`, `lac`, `start`, `trim` and the incarnation; `read` serves a sealed epoch's entries (`to` is the caller's closed `L`); `recover_run` writes entries into a sealed epoch, accepted only where the replica holds nothing or identical bytes. Refusals include `BelowStart` (an ordinal in `[trim, start)`). Transport actions exist for all of them (`internal:serverless/log/{seal,read,recover}`), served on the replica lane.
- **Register** (`oss_cluster::log_ensemble::Ensembles`): `open` raises the floor to the new epoch; `close(from, epoch, opener, last)`; every `Err` re-read. One fragment per epoch in slice 2 (ensemble change is slice 4).
- **Writer**: `QuorumLog` (append, open, end), `NodeLogCommitter` quorum arm. An ended epoch ends the log (terminal).
- **Takeover** (`oss_writer::takeover`, [writer-takeover](../writer-takeover/SPEC.md)): `adopt` replays, per shard, the records of every writer the head names, oldest first, after the published commit's `max_seq_no`; `Predecessors` makes one `NodeLogTakeover` per predecessor node. `NodeLogTakeover` fences the S3 log's epochs (from the lease), reads each epoch's last header (which carries the running index of unpublished runs per shard), then a shard's records from the headers and bodies of the blobs that index names.
- **Frames**: a quorum entry is the same bytes as an S3 log blob (`node_log_format::encode`), so headers, bodies and the running index are already in every entry.

## Decisions

### T1. Closing an epoch (ADR Q6 steps 1 to 4)

`oss_writer::log::quorum::close::close_epoch(state, link, writer, epoch)` for one epoch of one node, from the register as read:
1. **No register write before the seal** (a change from ADR Q6 step 1, for review). The register's floor is already at or above `epoch` (an open raises it), and the replicas' seals are the fence: a replica that sealed refuses every append at or below `epoch`, so the old writer cannot get a write quorum once a seal quorum exists, and its append ends its epoch on `Fenced`. A floor bump would only tell the old writer earlier; the register is written once, by step 4. *Alternative:* ADR Q6's floor CAS first (one more CAS per epoch, and a "bumped but unclosed" state that every successor must redo).
2. **Seal** on the fragment's replicas, one call each in parallel, bounded by the seal timeout; a replica counts only when its incarnation matches the fragment's. Wait for a seal quorum (2 of 3). `L` = the highest `last` answered; `lac` = the highest `lac` answered.
3. **Recover** `(lac, L]`: read each entry from a sealing replica that holds it (the one that answered `L` first), and `recover_run` it to the fragment's replicas that answered a lower `last`, until a write quorum (2 of 3, counting replicas that already held it) holds every entry up to `L`. Identical bytes only, so two successors at once write the same bytes. An entry no sealing replica holds stops recovery at the entry before it (ordinals are contiguous on every replica, so an entry above a hole was never on a quorum and was never acked); `L` is lowered to that.
4. **Close**: `Ensembles::close(epoch, opener, Some(L))` (or `None` for an empty epoch). The first close wins; a successor that finds it closed takes `L` from the register.

A seal quorum that cannot be had (two replicas down) fails the close: the takeover fails and is retried by the existing open backoff. Nothing is guessed.

### T2. Which epochs a successor closes

All epochs of the predecessor's register that are `open`, oldest first, each before the shard is read; closed epochs are read as they are. The register is read **after** the shard's head is taken: the writer opens an epoch in the register before it admits a shard to it, and admission reads the head, so an epoch opened after that read admits none of the taken shards, and one opened before is in it (the S3 log's lease argument, with the register as the record). A seal quorum and a write quorum (own copy and a peer) always share a replica, so once a seal quorum exists the old writer cannot land another entry in the epoch. The register is read once per batch of takes per predecessor (`Predecessors` already makes one reader per node per batch). A register naming no epoch, or none for the shard, means nothing to replay.

### T3. Reading a closed epoch per shard

`NodeLogTakeover`'s reading (last header per epoch, running index, headers and bodies) becomes generic over where entries come from: a private trait `Entries { fn ends(); fn read_entry(epoch, ordinal); fn read_body(epoch, header) }`, implemented by the S3 log (today's code, unchanged requests) and by a quorum reader. The quorum reader's end of an epoch is `L + 1`; it reads whole entries from one replica of the epoch's fragment at a time (`read` up to `L`, at most 4,096 entries or 16 MiB a call), keeps them in the existing body cache bounds, and moves to the next replica on a failure, a `Trimmed` or a `BelowStart` refusal. If no replica holds an entry the index names at or above the shard's published position, the takeover fails (as an S3 read failure does). `BelowStart` from every replica for an entry below the trim the predecessor last sent means it was published, and the index never names it (the running index starts at the trim).

### T4. The node's own epochs

- **Restart in place.** `QuorumLog::open_epoch` that finds an epoch of a previous process `open` (today `PreviousOpen`) closes it with T1, then opens the next. The restarted process's shards re-open through their heads, which name this node as the previous owner, so the takeover path (T5) replays them from the closed epoch.
- **Ended epoch.** An epoch that ended in process (fence, own refusal, unknown streak) is closed with T1 by the same process before the next open, instead of making the log terminal. The committer keeps the shards' tracked positions in the closed epoch (they stay unpublished until a publish covers them, as in S3); its next window opens the next epoch. A fence means another node is taking over, so the shards' admission at the next epoch fails and they are let go, as in S3.
- **Own head with unpublished entries** (refused in 2e-iii-b): opens by `acquire` naming this node, and replays as a takeover.

### T5. Takeover of `ebs` shards

- The opener drops the 2e-iii-a refusal (`NO_EBS_TAKEOVER`) and takes `ebs` heads with `acquire` as hybrid ones.
- For an `ebs` shard, the predecessor reader of a writer the head names is the quorum one (T2, T3) over that node's register and peers; for a hybrid shard, the S3 one, unchanged. Chosen by the slot's final `ebs` mark.
- The replay rule is today's (ADR Q6, corrected): from the position after the published commit, skipping records at or below its `max_seq_no`, bounded by `L`.
- A head naming a writer whose register cannot be read or whose epochs cannot be closed is not taken (the takeover fails and retries), and the writer stays named (writer-takeover AC-9 for the quorum reader).
- The lease revoke of a dead owner stays as it is (fencing a live but presumed-dead holder is the seal's job, not the lease's).

### T6. Peers and calls

`LogPeer` gains `seal`, `read` and `recover_run` (signatures as built: see "Sub-slice 3a as built"); `TransportLogPeer` implements them over the existing actions (bounded by the call timeout, answers reserved from the transport pool). The writer's own replica is called in process. Seals and recovers run on the takeover thread, never on the append workers.

### T7. Cost and bounds

- No S3 request: register reads/CAS go through the `StateStore` (one read per predecessor per batch, one CAS per closed epoch).
- Per closed epoch: 3 seal calls, recover calls for `(lac, L]` (normally 0 or 1 entry: everything up to `lac` is on a quorum), and read calls for the shards' runs.
- Memory: reads use the existing body cache bounds; a recover run holds at most one run (256 entries, 16 MiB).

### T8. Not in this slice

Ensemble change and GC of closed epochs on the replicas (slice 4), `async` durability (slice 4), multi-fragment epochs (a register naming more than one fragment for an epoch is refused at close: fails closed until slice 4), measurements (slice 5).

## Sub-slices

- 3a: `LogPeer` seal, read, recover; transport and in-process implementations; tests of wire mapping.
- 3b: `close_epoch` (T1) with fault tests: one replica down, the `L` replica down after seal, two successors at once, a live writer fenced mid-append, an empty epoch, a hole above `lac`.
- 3c: generic reading (T3) and the quorum reader; S3 reads unchanged (request counts pinned).
- 3d: own epochs (T4): restart in place, ended epoch closed and the log continues.
- 3e: takeover wiring (T5) and a booted test: a writer killed with acked unpublished `ebs` writes; a successor in another zone takes the shard and serves every acked write.

## Acceptance criteria

- AC-1: `close_epoch` closes an epoch at the highest entry a seal quorum holds; every entry up to `L` is on a write quorum afterwards; an entry above a hole is not in `[0, L]`.
- AC-2: after a seal quorum, an append of the sealed epoch by the old writer is refused (`Fenced`) by every sealed replica, and the old writer's append answers `Unknown { end: true }` without a write quorum.
- AC-3: two successors closing the same epoch at once both end with the register `closed(L)` at the same `L`, and the replicas hold identical bytes.
- AC-4: with two replicas of a fragment unreachable, `close_epoch` fails and writes nothing to the register.
- AC-5: a takeover of an `ebs` shard replays every record that was acknowledged and not published, and no record from above `L`; hybrid takeovers make the same S3 requests as before (request counts pinned).
- AC-6: a writer restarted in place closes its previous process's open epoch and opens the next; its `ebs` shards reopen and serve every acked write.
- AC-7: an epoch ended in process is closed by the same process, and the next window lands in the next epoch; the committer is not terminal.
- AC-8: booted, three zones: a writer killed after acking `ebs` writes it had not published; a successor takes the shard and a search finds every acked write.

## Design reviews

Two independent reviews (2026-12-09), both "accept with changes", agreeing on every blocking point below; where they differed in detail the safer reading is taken, so no tie-break. Both confirmed: the seal fences, any 2-of-3 seal quorum meets every write quorum, recovery writes identical bytes only, the first close wins, and omitting ADR Q6's floor CAS (T1.1) is safe while an epoch's fragments never change (slice 3). The decisions below **supersede** T1 to T8 where they differ.

- **D1. `L` from the seal answers only; read failures fail the close** (replaces the "hole" rule). Each sealing replica holds the contiguous run `[max(start, trim), last]` of its answer. `L` is the highest `last` of the seal quorum. Recovery reads `(lac, L]` from replicas whose answered run covers each entry; if a read fails or no answered run covers an entry, the close fails and is retried from a fresh seal (any seal quorum's highest `last` is a valid `L`). `L` is never lowered because a read failed. AC-1 becomes: no entry a write quorum held before the seal lies above `L`, and every entry up to `L` is on a write quorum afterwards, or the close failed.
- **D2. Per-target recovery.** Each target is filled from its own `last + 1` (a replica refuses a gap), or from the first entry above the trim when it holds nothing of the epoch. A target whose run cannot be extended (what it lacks is below the source's trim) is skipped: the close then proceeds with one live copy of `(lac, L]` when that is all there is, counted (`closed_one_copy`) and listed under Known until slice 4's repair. T7's "0 or 1 entry" holds only for current peers.
- **D3. The register is read again after every head take.** `Predecessors` is long-lived in the node, so a reader cached from an earlier take could miss an epoch the predecessor (alive, presumed dead) opened since, with acked writes for a shard whose head it still held. The quorum reader re-reads the predecessor's register after each acquire and closes every open epoch it has not closed yet; its cache is keyed by the register's generation. One `StateStore` read per take (T7 corrected; the store may itself be S3).
- **D4. A process never seals its own live epochs, and a deposed process stops.** A process closes only epochs below the first epoch it opened, and never one whose opener nonce is its own (live or unseen). When it finds an open epoch above its own opened by another nonce (another process of this node id), it is deposed: its log goes terminal and seals nothing. When a takeover's predecessor is this node, a shard with tracked runs in this process's live epoch is read from the own copy with `read_live`, unsealed (as S3's `unfenced` read), and nothing is sealed.
- **D5. Epoch churn against the 64-epoch caps.** The register keeps at most 64 epochs and a replica 64 live epochs per writer; nothing collects them before slice 4. This slice: (a) closes an empty epoch with `None` and prunes register epochs closed empty; (b) bounds how often a process opens epochs after an ended one (the existing open backoff, doubling from 1 s to a minute, counts each ended-epoch reopen); (c) counts epochs held (`epochs_held`) in stats and warns at 48. Known: a node that ends more than about 60 epochs before slice 4's GC stops opening (`Full`), as today.
- **D6. Reading.** `read` answers `Lacks(o)`, `NotSealed`, `Trimmed{trim}`, `Broken` or `Corrupt` (never `BelowStart`, which is a put refusal; the T3 sentence about it is withdrawn). The reader: `Lacks` and `Broken`/`Corrupt` move to the next replica; `NotSealed` seals that replica first (idempotent, safe on a closed epoch) and reads again; `Trimmed{trim}` proves entries below `trim` published (the trim never passes an unpublished entry, writer AC-11) and skips them. An entry the running index names at or below `L` and above the shard's published position that no replica serves fails the take: never mapped to S3's "blob never landed" skip.
- **D7. The shared reading seam is two traits:** an epoch source producing the per-epoch ends and last headers (S3: today's fencing and `fenced_within`; quorum: register, `close_epoch`, entry `L` read whole), and an entry source (`read_entry`, `read_body`, `read_slice`). Per-shard iteration (`records_from`, `read_runs`, `max_seq_no_of`, `holds`, `named`, the seq-no filter) is shared. The quorum entry source reads whole entries (at most 16 MiB) and keeps them in a per-batch whole-entry cache with its own byte budget, so slices of one entry never refetch across zones. ADR Q4's per-replica per-shard index is settled as "decode at the successor": whole entries cross zones (recorded as a deviation; cost in T7). An AC pins quorum read calls and bytes as AC-5 pins S3 requests.
- **D8. `Predecessors` keyed by (node, log class)** and returning a reader trait object; the quorum factory does not answer `None` because the predecessor's lease is gone (only a register naming no epoch for the shard means nothing to replay). The reader is chosen by the slot's final `ebs` mark (a deviation from ADR Q1's "the head's writers entry names the log class", sound because the mode is final; recorded).
- **D9. Threads and timeouts.** A takeover's seals and recovery run on the opening thread, bounded by a new dynamic setting `serverless.wal.node_log.quorum.seal_timeout_millis` (5000). The in-process close of an ended epoch (T4) runs on the committer's flusher inside `open_epoch`, bounded by the same timeout; windows meanwhile fail fast as today while no epoch is open. Restart in place has one closer: `open_epoch` (the takeover reader of this node's shards finds those epochs closed and reads them). `abandon` follows the same path. After a close, the committer drops tracked runs above `L` in the closed epoch.
- **D10. Close conflicts.** `close` swaps on the generation read before the seal. On a conflict, re-read: epoch closed → take its `L`; the epoch's fragments changed → seal again; otherwise retry the close at the same `L`. Seal answers are checked against the fragment's incarnations by the caller (the seal request carries none); a mismatching answer never counts and never lowers `L`. Slice 4 obligation: an ensemble change between a seal and its close could add unsealed replicas, so slice 4 brings back a register mark before the seal (ADR Q7's "moved floor means Fenced"); ADR Q6 step 1 and W4's floor wording are amended to say so.
- **D11. Scope added:** `refuse_open(ebs, writers)` relaxed with the opener refusal; the node-log fencing suite run against the quorum backend (ADR slice 3); the proactive takeover pass, the dead-log janitor, `open_logged::choose` and the hand-back reader are checked for `ebs` shards and either routed to the quorum reader or refuse `ebs` explicitly (each listed in 3e). The ADR's model check stays a precondition for lifting the 501; 3b's fault tests extend the 2c harness.
- **Acceptance criteria amended:** AC-1 per D1; AC-2: an append that reached the own copy and a peer before the seal quorum formed lies at or below `L`, and no append lands after it; AC-3: one `L` in the register, the loser takes it, identical bytes on the replicas; AC-5's "no record above `L`" with an unacked entry planted on the writer's own copy only; AC-6 moves to 3e. Added:
  - AC-9: a predecessor alive after its seal opens the next epoch and admits a shard whose head it still holds; a later take of that shard closes and replays that epoch too (D3).
  - AC-10: a process never seals its own live epoch; a process finding an epoch above its own opened by another process of its node id goes terminal and seals nothing (D4).
  - AC-11: recovery fills a lagging target from its own last entry; a target that cannot be extended is skipped and counted (D2).
  - AC-12: losing the replica that answered `L` after the seal fails the close; it never lowers `L` (D1).
  - AC-13: a seal answer with the wrong incarnation is not counted and never lowers `L`.
  - AC-14: a successor that dies mid-recovery leaves the epoch open, and another successor closes it at an `L` no lower than any acked entry.
  - AC-15: `Lacks`, `NotSealed` (sealed then read) and `Trimmed` move or skip reads as D6 says; quorum read calls and bytes are pinned for a fixed log.
  - AC-16: a register naming two fragments for an epoch fails the close (slice 4).
  - AC-17: a node with hybrid and `ebs` shards named in one batch gets one reader of each class (D8).
  - AC-18: empty epochs are closed `None` and pruned; `epochs_held` counts the rest (D5).
  - AC-19: the transport peer's seal, read and recover carry the replica's answers unchanged: a seal's last, confirmed entry, start, trim and incarnation; a read's entries in the cleared buffer and its end (`Done`, `Lacks`, `More`); refusals (`NotSealed`, `WrongIncarnation`, `Mismatch`, `Fenced`, `Trimmed`) as refusals; a replica running no journal as `PeerError::Off`; a read answer no replica gives for the range (ordinals not consecutive from `from`, past `to`, an end not naming the next ordinal, another incarnation, past the largest answer) and entries past the transport pool fail the call (T6, sub-slice 3a).

## Sub-slice 3a as built

- `LogPeer` gains `seal(node, writer, epoch)`, `read(node, range, incarnation, out)` and `recover_run(node, run)`. The incarnation T6 put on the seal rides on the read instead: the seal answers the replica's incarnation, and the successor checks it (D1, AC-13); a read naming an incarnation is refused `WrongIncarnation` by a replica that restarted since.
- `TransportLogPeer` (crates/node/src/quorum_peer/sealing.rs) sends them over the existing seal, read and recover actions with the call timeout. A read answer past the largest one (`MAX_READ_ANSWER_BYTES`) or shaped unlike any replica's (checked because recovery writes these bytes to other replicas by ordinal) fails the call; otherwise its entries' bytes are reserved from the transport pool and copied into the caller's buffer, cleared first as the replica's own read does. Once the call returns, the caller accounts for the buffer (3c's entry cache charges it). `Off` and `Starting` are peer errors, as on appends.
- The in-process replica already had all three; the test doubles in crates/writer/tests/it/quorum_log/rig.rs and crates/node/tests/roles/writer_ebs.rs implement them for 3b, through the same reachability as appends (down, slow) and refusing a read naming another incarnation. Per-call counters for seals, reads and recovers come with 3b's tests that pin them.
- Reviews (2, both read-only): a reply up to the client's 100 MiB frame could be copied past a fixed 16 MiB reservation, and the transport peer appended to the buffer while the replica clears it; both fixed as above. Answers are checked for shape; the doubles follow down and slow peers.
- The transport peer tests moved to crates/node/tests/ebs_quorum_log_boot/peer.rs (the booted file was at 488 lines).

## Sub-slice 3b as built

- `oss_writer::log::quorum::close_epoch(ensembles, link, writer, epoch, CloseConfig)` (crates/writer/src/log/quorum/close.rs, close/recover.rs) answers `Closed { last, recovered, skipped, one_copy, wrong_incarnation }` or a `CloseError` (`NoSuchEpoch`, `Fragments(n)` for more than one fragment, `NoSealQuorum`, `Recovery`, `Register`). An epoch already closed answers its `L` with no call.
- Seals go out at once on one short-lived thread a replica (each call bounded by the transport's timeout); the close waits up to `seal_timeout` for a seal quorum, and answers already in when it forms count too. It does not wait for the third replica once a quorum is in (any quorum's highest `last` is a valid `L`, D1); a third that answers later is not recovered by this close.
- `L` is the highest `last` answered (a replica's `last` is at least its trim minus one, so an epoch trimmed away closes at the entry below its trim); the confirmed entry is the highest `lac` answered. Each answered replica behind `L` is filled from its own last entry plus one, or, holding nothing of the epoch, from the first entry the holder of `L` keeps (its trim, at most the confirmed entry plus one; D2); the source of an entry is the answered replica holding it with the most past it. Reads are at most `MAX_RUN_BYTES` past their first entry, recovered runs at most `MAX_RUN_ENTRIES` and `MAX_RUN_BYTES`.
- An entry no answered replica holds: at or below the confirmed entry, the target is skipped and counted (`skipped`; published, or on a replica that did not answer); above it, the close fails. A read or recover that fails or is refused, or a holder lacking what it answered holding, fails the close (D1); nothing is written to the register then.
- Read answers are checked before any byte is recovered: entries one by one from the entry asked, each range inside the buffer (the transport peer checks too; `LogPeer` is a trait).
- A seal quorum is a majority of the fragment's replicas (2 of 3).
- `one_copy` is set when entries above the confirmed one exist and fewer than two answered replicas hold `L` after recovery.
- The register close swaps on the generation read before the seal. A conflict or unseen write is decided from the value after it: the epoch closed at this close's `L` keeps this close's counts (its own write landed late, or another close agreed); closed at another `L` answers that `L`; re-opened or with other fragments starts again from the seal; otherwise the close is retried at the same `L` on the new generation. At most four register writes.
- Reviews (2, read-only, both "ship"): frames out of range or out of order are refused before recovering; the empty target starts at the holder of `L`; a late-landing own close keeps its counts; attempts counted once a register write; quorum from the fragment's size; test races fixed. Not done: a recover refused `BelowStart`/`Gap` because another successor got there first fails the close (safe, retried by the caller); seal refusals are not counted in `NoSealQuorum`.
- `seal_timeout` defaults to 5 s; the setting `serverless.wal.node_log.quorum.seal_timeout_millis` (D9) is wired in 3e with the takeover, which is its first caller. Close counters reach node stats in 3e too.
- Test rig (crates/writer/tests/it/quorum_log/rig.rs): per-call counters, failing reads or recovers by node, a hook before each seal, and an edit of seal answers.

