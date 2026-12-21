# 0901: The quorum write log for EBS indices

**Status:** Accepted for the branch `feature/ebs-mode` (ADR 0900, slice 5), 2026-12-08, after two independent reviews. Both accepted with changes and agreed on every blocking change, so no tie-break was needed. The changes are folded into the text below and listed in "Review".

## Context

ADR 0900 makes `LogDurability` a plug. Today it has one backend: each node's write log is a run of conditional-create PUTs to the object store, one slot a window ([node-log-committer](../specs/node-log-committer/SPEC.md)), fenced by a successor's conditional create in the next free slot ([node-log-fences](../specs/node-log-fences/SPEC.md)) and replayed from the fenced epochs ([node-log-replay](../specs/node-log-replay/SPEC.md)). An acknowledged write is on S3 once its window's PUT lands.

An index in the `ebs` storage mode (`index.serverless.storage.mode: ebs`, refused with 501 today, [ebs-opt-in](../specs/ebs-opt-in/SPEC.md)) keeps its data on node disks. Its acknowledged writes must survive the loss of one AZ without S3. ADR 0900 section 4 fixed the shape: one log per node, replicated to peers in other AZs, fenced by a per-node log epoch held in an ensemble register, with write and seal quorums that intersect. This ADR settles what ADR 0900 left to it, and corrects ADR 0900's replay wording (see Q6).

Constraints from the project: one write log per node, never per shard; fencing by conditional create or CAS, never a lock or a lease; group commit (one round trip acks a batch); requests and bytes scale with nodes and bytes, not records; settings are persisted OpenSearch-style settings, stock names reused where they fit; a feature with a measured downside is a setting. Hybrid (S3 durable) stays the scale default (owner, 2026-12-08), so nothing here may cost a hybrid-only node anything.

The design is a BookKeeper-style single-writer log whose configuration lives in an external register (Vertical Paxos shape). Terms used below: an **entry** is one window's frame, named `(epoch, ordinal)`; a **fragment** is a run of entries with one replica set; **LAC** (last add confirmed) is the highest entry the writer knows is acked; **L** is the last entry of a sealed epoch, fixed by `closed(L)` in the register.

## Decision

### Q1. Which writes go through the quorum log: two logs a node, one per durability class

- The S3 log (today, unchanged byte for byte) serves hybrid shards; a quorum log serves `ebs` shards, each with its own window and committer. Still one log per node per class, never per shard. A hybrid-only node never opens the quorum log, its lane or its register.
- One shard's records never split across logs: the storage mode is final and `ebs` is refused in buckets ([ebs-opt-in](../specs/ebs-opt-in/SPEC.md) O8). A bulk request that spans both kinds of shard waits on both logs.
- A shard head's `writers` entry names the log class and epoch it means; a takeover fences both logs of a dead node.
- Quorum-log epochs live in the ensemble register (Q3), never in the node lease's epoch list; the lease janitor never touches them.
- `ShardAdmission` per (epoch, term) carries over unchanged.

Rejected: one log with durability per window (a hybrid write on a mixed node waits for the slower path); a node is either hybrid or ebs (a placement rule that the copy gate and repair would have to honour).

### Q2. Who holds the log: the writer plus two peers in the two other AZs

- Three replicas. The **write quorum is the writer plus any one peer**, so every acked entry is on the writer. An ack waits for the writer's fsync and the faster peer: one cross-AZ round trip; bytes go to both peers.
- The seal quorum is 2 of 3. It intersects every write quorum.
- What it survives: one failure, an AZ or a volume, not AZ+1 (Aurora's 4 of 6 does). After losing the writer's AZ, exactly one peer copy of the fastest-acked entries is guaranteed until recovery re-replicates them, and a seal needs both survivors: one slow survivor stalls takeover (liveness, not safety).
- Peers are chosen by rendezvous over live nodes in the other AZs, no table. With fewer than 3 AZs `ebs` stays refused.
- *Amended by [ebs-zone-loss-writes](../specs/ebs-zone-loss-writes/SPEC.md) (two reviews agreed):* with three AZs, losing the writer's AZ left its successors one other AZ, so they could not open an epoch and the shards refused writes until the AZ returned. When an open or a roll finds only one other AZ answering, it now takes both peers there (a degraded epoch; `serverless.wal.node_log.quorum.degraded_zones`, dynamic, default on). Write quorum, seal quorum and format are unchanged and every ack still spans two AZs, so durability is as above. The cost is availability: while degraded the seal quorum sits in that one other AZ, and losing it as well wedges the writer until one of the two AZs returns (shown by the model's `zones-wedge`). Once two other AZs have been live for `roll_after`, the writer's upkeep ends the degraded epoch and the next open picks one peer in each.
- **The writer's own copy is a replica like the others** (Q4's state machine, same floor checks). Otherwise a successor seals the writer's replica plus peer 1 while a deposed writer process appends locally plus to peer 2, and that write is acked and lost.

Rejected: three peers not counting the writer (two remote fsyncs a write); two replicas (any one down stops writes).

### Q3. The ensemble register, in the `StateStore` plug

`cluster/log-ensembles/<node>` holds:

- the current epoch: a floor; a writer's live epoch is the one it CASed itself;
- per epoch still needed: `open`, or `closed(L)`; and its fragments, each `(first ordinal, replicas, each with its incarnation id)`;
- epochs and fragments wholly below the trim point are pruned at the next CAS, so the value stays within `max_value()`.

Rules:

- Every epoch a shard head may still name is kept, as today's lease names a list of epochs, until no head names it (the node-log-trim janitor rule).
- Every `Err` from a register write is ambiguous: re-read before acting. The writer sends nothing to a new fragment until its CAS is known to have landed.
- It costs one CAS per epoch bump, ensemble change or close; the write path never reads it. A writer restarting in place reads it once at boot.
- `ebs` indices cannot be accepted before a `StateStore` backend that spans AZs (the `state` role, ADR 0900 slice 4): an S3 register makes S3 a takeover dependency. Acceptable while `ebs` is behind 501.

Rejected: the epoch kept on the replicas with a Paxos round over them (a second consensus protocol to verify).

### Q4. Replica storage and the wire

The replica contract:

- **Durable floor and highest epoch.** A replica persists, per writer, the highest epoch it has seen and the seal floor, fsynced before it answers; a restart never forgets them and so never accepts a zombie's appends.
- **Atomic seal.** Setting the floor and reading the last entry is one step; the floor is fsynced before the seal is answered.
- **Incarnation id (BookKeeper's cookie).** Each replica's log directory carries a random id made when it is created. A rebuilt volume or a writer restarting on a new volume has a new id; an answer from an id that differs from the fragment's is not counted in a seal quorum for that fragment. A wiped disk never answers a seal as "empty".
- **Fragment start.** An append carries its fragment's first ordinal; a replica refuses a first append that does not start there, so a lost first window cannot become a silent hole.
- **Fixed bytes.** For a given `(epoch, ordinal)` the bytes never change. A retry resends identical bytes; a replica that already holds an identical frame at that entry answers success. A failed or unknown append is retried at the same entry and does **not** bump the epoch: the epoch changes only at takeover or restart.

Storage and actions:

- Entry ids are `(epoch, ordinal)`, ordinals contiguous across an epoch's fragments; replay order is epoch, then ordinal.
- A replica keeps one journal on its local disk (`quorum-log/` inside the local copy directory; ⚠️ Corrected 2026-12-08 by [ebs-quorum-log part 1b](../specs/ebs-quorum-log/SPEC.md): the draft said a sibling `logs/`) with one group fsync across all writers it serves, and an index by (writer, epoch, ordinal); frames are length-prefixed and CRC32'd as the pin log is. One fsync per writer per window would hit EBS IOPS limits at short windows. The record encoding inside a frame is the node log's window body ([node-log-format](../specs/node-log-format/SPEC.md)), so replay reads the same records whatever the backend.
- **Per-shard index.** The replica keeps each frame's per-shard index (the window header's running index, sent once per frame), so `read` can return one shard's slices (⚠️ built in slice 3, not slice 1: whether the replica stores the index or decodes the stored header at read time is decided there, and either way the answer carries each slice's term, records and `max_seq_no`). Without it every successor of a dead node reads the whole tail across AZs. ⚠️ Corrected 2026-12-09 by [ebs-quorum-index](../specs/ebs-quorum-index/SPEC.md): a running index in every frame makes each header grow with the unpublished span and the log's bytes with its square (612 MB a replica at 40,000 unpublished records, [ebs-quorum-measure](../specs/ebs-quorum-measure/RESULTS.md)). Quorum entries are node-log format version 3, which has no running index. Only this repository's quorum log writes or reads them; the Java shell logs to S3 and never meets them, so version 3 has no Java counterpart and its decoder is tested on Rust-written bytes, truncated and corrupt cases included (an exemption from the format crate's Java-bytes rule). The replica keeps nothing per shard: the takeover reader derives each shard's runs at fence from the entries between `L`'s trim point and `L`.
- Actions, on their own transport lane:
  - `internal:serverless/log/append` `(writer, epoch, fragment first, ordinal, LAC, trim, frames)`: a run of consecutive frames, decided under one lock with one sync. Refusals: `Fenced` (epoch below floor or highest seen), `Gap` (with the replica's last ordinal; the writer resends from its local file, never from memory).
  - `internal:serverless/log/seal` `(writer, epoch)`: sets the floor, answers last ordinal, highest LAC seen and incarnation id.
  - `internal:serverless/log/read` `(writer, epoch, from, to ≤ L, shard or all, max bytes)`: only on a closed epoch, never past L, even from a replica holding more.
  - `internal:serverless/log/recover` `(writer, sealing epoch, ordinal, frames)`: a write allowed past the floor, accepted only where the replica holds nothing or identical bytes.
- **Trim** rides the append, so it costs no extra call, and is refused together with a fenced append. It applies only to the writer's own live epoch. The trim point is the publish-after-copies swap (ADR 0900 section 4, including the copy count 1 rule that keeps the log), never above retained runs. An idle writer's last trim reaches its replicas on its next append; that is accepted.
- **Placement** (decided with slice 1, [ebs-quorum-log](../specs/ebs-quorum-log/SPEC.md), after its two reviews): the replica lives in its own crate, `oss-quorum-log`, below `oss-writer` (which calls it in process for the writer's own copy) and `oss-node` (which serves it on a lane), since peers may be nodes built without the writer.
- **Lagging peer.** A peer that falls more than a bounded number of bytes behind the writer's LAC, or that misses the ack timeout repeatedly, is replaced (Q7). Gap resends read the writer's local file and grow no memory.

### Q5. Group commit: pipelined, not a fixed timer

- The quorum log's window closes when the previous append returns, with a minimum window as a floor and a maximum window and appends-in-flight cap as bounds; the writer's local fsync runs in parallel with the peer sends. With one append in flight and a fixed timer a node caps at about 1 / (window + round trip) appends a second.
- Acks complete in order: an entry is acked when it and every earlier entry are on a write quorum (contiguous prefix).
- *Note, after measuring ([ebs-quorum-writer](../specs/ebs-quorum-writer/SPEC.md), 2f):* with at most one call in flight per replica, several windows in flight cannot shorten the wait for a peer's run already out, so slice 2 runs one append in flight with a window floor key (`window_micros`, default 0). An appends-in-flight cap needs several ordered runs in flight per replica, which changes the replica's contract; it is deferred to a design of its own.
- Settings live under `serverless.wal.node_log.quorum.*` (no stock key fits). S3-only knobs (PUT budget, hedging) stay out of it. The floor was measured (2f): default 0, since a floor helps closed-loop clients and costs a lone writer.

### Q6. Takeover: seal, recover, close, replay

**Replay rule (corrects ADR 0900 section 4).** Replay is today's rule ([writer-takeover](../specs/writer-takeover/SPEC.md), AC-3): the records of the writers the head names, oldest first, from the position after the published commit, skipping records at or below its `max_seq_no`, and bounded by L. Term fences publish (the register swap), not replay. "Skip entries below the head's term" is withdrawn: on a crash takeover every acked record of the dead writer is at the older term.

A successor of a dead or presumed-dead node, for each epoch up to the one current at acquire:

1. CASes the register floor past it, if not already. *Amended by slice 3 ([ebs-quorum-takeover](../specs/ebs-quorum-takeover/SPEC.md) D10):* while an epoch's fragments never change, the replicas' seals are the only fence and no register write precedes them; slice 4 (ensemble change) brings a register mark before the seal back. A writer still appending is refused by any replica that sees the seal, sees `Fenced`, bumps (one CAS) and is refused for the shard at its next admission.
2. Seals on a seal quorum of matching incarnation ids and takes `L` = the highest last ordinal answered.
3. **Recovers inside that epoch:** rewrites entries above the highest LAC seen up to `L` back into the epoch's own replicas with `recover` (identical bytes only), to a write quorum. Recovery is idempotent; two successors at once write the same bytes.
4. CASes `closed(L)` into the register. The first to close wins; others read `L` from the register. A bumped but unclosed epoch is not proof of a seal (the bumper may have died): a successor that sees one redoes 2 and 3.
5. Replays only after `closed(L)` landed, reading `[trim, L]` of its own shards.

Only a writer restarting in place opens `e+1`, starting at ordinal 0 of a new epoch, after closing `e` as above. An acquire-based takeover seals even if the holder turns out to be alive, as today's S3 fence breaks a live holder's log.

**A cooperative move reads no log.** A live move uses [ADR 0108](0108-a-moving-shard-is-opened-before-its-head-changes-hands.md)'s T1: the holder publishes the shard's tail under the quiesce before the head moves, so the new writer needs nothing from the old log. Reading a live log without sealing (0108's T2) is not allowed: the old node admits once per (epoch, term) and could keep acking the moved shard at the same term, and an unbounded read could miss an entry acked on another replica or replay one never acked. A per-shard fence frame is left to a later ADR.

Timeouts (membership, ack, seal) affect liveness only; no clock decides safety.

*Amended by [ebs-quorum-force-close](../specs/ebs-quorum-force-close/SPEC.md) (two reviews agreed):* a crash followed by the loss of two of an epoch's three replicas is beyond Q2's one failure, and it left the epoch unclosable for good. An operator may now close such an epoch without a seal quorum through `POST /_serverless/quorum_log/{node}/_close_open_epochs?accept_data_loss=true`. This is allowed only with proof that no write quorum can form again: the writer's own copy sealed, or every missing replica answering with another incarnation or named lost by the operator. Never on silence, and never by a takeover.

*Amended by [ebs-own-force-close](../specs/ebs-own-force-close/SPEC.md) (two reviews agreed, a third decided the write hold):* a writer restarted on its own disk closes a previous process's open epoch on its own copy's proof alone, when no seal quorum answers: its own replica answered the seal with the incarnation of the journal it holds, and every peer that did not answer is rebuilt or has no live lease (liveness only: a peer that is only away is waited for). Never on a peer's word, never for an epoch the process ended, and its shards publish the replayed tail before serving a write.

### Q7. A replica that fails

- A replica is failed when it misses the ack timeout a bounded number of times, falls past the lag bound, or its lease ends.
- The writer picks a replacement by rendezvous in the lost replica's AZ (else another AZ), copies the epoch's unpublished tail (trim point to its current ordinal) to it, then CASes the register on the generation it last read with a new fragment starting at its **lowest unacked ordinal**; entries pending past that are resent to the new set with identical bytes. Old-fragment entries that were never acked sit on the writer alone and can only be acked in the new fragment.
- A CAS conflict, or an `Err` followed by a re-read, that shows a moved floor means `Fenced`: every caller in the window gets `Fenced`, and the change is never re-applied on top of the new value.
- Windows wait while the CAS is in flight, bounded by the ack timeout, then fail as an unknown outcome (retried at the same entry, Q4).
- Copying the tail first means an old fragment never stays at one copy; a sealed epoch with a replica lost later is re-replicated by the epoch's recovery (Q6) or, for a closed one, by the repair walk reading `[trim, L]` from a survivor.
- As built (slice 4, [ebs-quorum-upkeep](../specs/ebs-quorum-upkeep/SPEC.md) U4): in-epoch replacement is not built. A failed peer ends the epoch at the next append it misses past the unknown cap, and the next open picks a new set; with old epochs collected (U1 to U3), ending an epoch is the ensemble change. A deliberate roll or in-epoch replacement with a closing mark comes with its own spec, after the model check covers an ensemble CAS racing a close. An epoch closed at one copy is not re-replicated yet.
- As built ([ebs-quorum-roll](../specs/ebs-quorum-roll/SPEC.md)): the slice 4 note above was wrong: while the other peer acks, a failed peer never ends the epoch (each landed append resets the unknown streak), so new entries stay on two copies. A writer now rolls instead: a peer that stays short of a landed entry for `serverless.wal.node_log.quorum.roll_after_seconds` (dynamic, default 30, 0 never rolls) is replaced by a live node in a zone other than the writer's and the remaining peer's that answered its incarnation first; the epoch ends without backoff and the next open closes it and opens on that set. No fragment changes, so no closing mark or model check is needed; a takeover racing a roll is a takeover racing an open. Measured (provisional, emulated register): one stall of about 80 to 110 ms on the appends queued across a roll, almost all of it the roll's 2 register GETs and 2 conditional PUTs, no failed write; nothing while every peer keeps up. In-epoch replacement stays the long-term design; idle writers (no append, no roll) and re-replication of the rolled epoch's two-copy tail are not built.

### Q8. Durability per index: stock `index.translog.durability`, faithful to stock

- Stock `async` defers only the fsync; writes are still replicated before the ack. Mapping it to "local only, never replicated" would lose data on an AZ loss where stock does not, so that meaning is rejected.
- Here, on an `ebs` index: `request` (default) = acked after quorum and fsync. `async` = the record rides the **same** quorum log, and the caller returns after the local append without waiting for quorum or fsync; replication and fsync continue in the background, the loss bounded by `index.translog.sync_interval` (stock, default 5 s). A later `request` entry reaching quorum also makes earlier `async` entries durable (contiguous prefix).
- No third log; the key is dynamic in stock and switching it live is safe, because one shard's records stay in one log.
- Hybrid indices keep today's behaviour whatever the value. The difference from stock (no replica shards; the loss window spans the writer's volume and AZ) goes in docs/compatibility.md. Templates copied from stock clusters may set `async` on new `ebs` indices; the docs say so.
- As built (slice 4, U5): deferred. An `ebs` write with `async` is acked after quorum and fsync, as `request` is (the key is validated and stored, not acted on): never less durable than stock, only slower. A faithful `async` (ack after the own journal write and one peer's receipt, neither fsync awaited) needs a replica "received" answer, a contract change taken with Q5's multi-run contract after the `async` measurement. Acking after the own copy alone is rejected: a process crash or AZ loss would lose writes stock keeps.

### Garbage collection of sealed logs

The register decides: once every shard that named a dead node's epoch is replayed and published past `L`, the successor that sees it CASes the epoch out of the register, and each replica deletes that (writer, epoch) from its journal at its next compaction, by reading the register's live epochs for writers it holds (one GET a writer at compaction, not per write). A replica's local directory listing is free.

As built (slice 4, U1 to U3): the register still decides, but a replica never reads it at compaction (compaction runs in the group-commit leader under the replica lock, and dropping only at compaction would wait on itself). A node upkeep thread reads the register of each writer whose epochs at the replica may be stale (more than one held, or the one held sealed), at most once a minute a writer, backing off to an hour, and tells the replica to forget every held epoch at or below the register's floor that it no longer lists: one journal record, the entries dropped, and an epoch at or below the forgotten one that is not held refused `Fenced` from then on. Segment snapshots are authoritative for each writer's epoch set, so a forget whose segment was compacted away is not undone by older segments. A live writer forgets its own published closed epochs in its next open; dead nodes' epochs, and a live node's epochs it cannot settle itself, are forgotten by a coverage pass built on the dead-log janitor's seams.

## Measurements required before any default

- Write p99 and throughput with the quorum log against the S3 log and against `async`, on the emulator with injected cross-AZ latency (provisional).
- Writer takeover time: seal, recover and replay, against today's S3 fence and replay; also with one slow surviving peer.
- Recovery bytes with and without the LAC bound.
- Cross-AZ bytes a write, including the per-shard index, and the cost against the S3 PUTs saved. (⚠️ Corrected 2026-12-09: version 3 entries carry no per-shard index; a write's cross-AZ bytes are its own entry's, see the correction under Per-shard index.)
- Replica fsync rate and IOPS per node at the chosen window floor.

Results (provisional, emulated round trips and S3, sandbox disk): [ebs-quorum-measure RESULTS](../specs/ebs-quorum-measure/RESULTS.md). They change no default and no setting. Briefly: acks at 0.6 to 5.5 ms p50 with both peers up 0.5 to 2 ms away (the rerun after the format fix), against 105 to 152 ms for the S3 log at its 100 ms window; a minute of writes taken over in under 0.8 s against 15.4 s; recovery as built re-copies the lagging replica's whole lag, not only the entries above LAC; two peers move at least twice each record's bytes across zones, so at the assumed prices the quorum log costs more in transfer than the S3 PUTs it saves above about 0.4 to 1.2 MB/s of records a node; replica groups hardly merge (about one entry a group, so about three fsyncs a node for each ack at light load).

## Build slices

1. Replica side: journal, durable floor and highest epoch, incarnation id, append/seal/read/recover/trim on a lane, refusals; a pure state machine with crash tests (torn frame, fsync lies modelled by truncation, restart forgetting nothing).
2. Writer side: the `LogDurability` seam in the committer, the quorum backend with pipelined group commit, the writer's own copy through the replica state machine, the ensemble register over `StateStore`, the second (quorum) log a node.
3. Takeover: seal, recovery, close, replay through the existing takeover reader; the node-log fencing suite run against the quorum backend.
4. Ensemble change, re-replication, GC of sealed logs; `index.translog.durability: async`.
5. Measurements; then lifting the `ebs` 501 needs ADR 0900's other conditions too.

## Consequences

- An `ebs` index's write pays one cross-AZ round trip and 2x its bytes in cross-AZ transfer; it saves its S3 PUTs.
- Hybrid-only nodes are unchanged: no second log, no lane, no register.
- Seal and recovery are consensus-adjacent and need a model check or deterministic simulation before `ebs` is accepted. It covers at least: a zombie writer, including one restarting in place; two successors at once; a successor crashing mid-recovery; an ensemble CAS racing a bump; a wiped replica answering a seal; a deposed writer appending during a seal; a torn tail; trim racing recovery; a forget racing a close and a take (slice 4).

## Review

Two independent reviews (2026-12-08), each briefed with the draft, ADR 0900, ADR 0108, the node-log specs and the code, not with a conclusion. Both: accept with changes; Q1, Q2 and Q3 right; Q6 unsafe as written; Q8 based on a wrong reading of stock. They agreed on every blocking change, all applied above:

- **Replay rule:** today's sequence-number rule bounded by L, not "below the head's term", which would skip every acked record of a crashed writer (Q6; ADR 0900 section 4 corrected).
- **Live moves:** T1 with no log read; any replay read only after the epoch is sealed and closed. An unsealed read of a live log can lose acks (same-term admission) or replay unacked entries (Q6).
- **Recovery:** inside the sealed epoch, identical bytes only, idempotent, closed by one CAS to `closed(L)`, bounded by a piggybacked LAC. The draft's "write to the fragment at e+1" put several successors in one epoch (Q6).
- **Replica contract:** the writer's own copy obeys the floor; durable floor and highest epoch; atomic seal; incarnation ids; fragment start on appends; fixed bytes per entry, idempotent retries, no epoch bump on failure (Q2, Q4).
- **Register:** every needed epoch with fragments, `closed(L)` and incarnation ids; pruned below trim; ambiguous errors re-read (Q3).
- **Ensemble change:** new fragment at the lowest unacked entry, CAS before sending, conflict means `Fenced` (Q7).
- **Q8:** a faithful `async` on the same quorum log (reviewer B's proposal, which also meets reviewer A's "faithful async or a new key").
- Also adopted: pipelined group commit instead of a fixed 2 ms timer (both); per-shard index kept by the replica (both); one journal per replica node with group fsync (B); tail copied to a replacement before the CAS (B); trim and GC rules; extra measurements; model-check scope; peers by rendezvous and `ebs` refused under 3 AZs (B).
