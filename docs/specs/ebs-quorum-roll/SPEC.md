# Quorum write log: rolling past a failing peer

Status: decided on 2026-12-09 after two design reviews (both "accept with changes", no conflicting changes, so no tie-break; see Design reviews). The ensemble-change follow-up of [ADR 0901](../../adr/0901-quorum-write-log-for-ebs-indices.md) (Q7) left out of slice 4 ([ebs-quorum-upkeep](../ebs-quorum-upkeep/SPEC.md) U4). Earlier slices: [ebs-quorum-log](../ebs-quorum-log/SPEC.md), [ebs-quorum-writer](../ebs-quorum-writer/SPEC.md), [ebs-quorum-takeover](../ebs-quorum-takeover/SPEC.md); measurements [ebs-quorum-measure](../ebs-quorum-measure/RESULTS.md).

## Problem

A writer's epoch has three copies: its own replica and two peers in two other zones. Write quorum is own plus any one peer; seal quorum is two of three.

When one peer stops answering (`PeerError`), it is retried every 20 ms for good; a hung peer keeps its slot busy until the transport times out; a peer answering `Full` or `Broken` is retried too. A peer more than `lag_entries` behind only gets catch-up runs. A slot is marked `lost` only when the own journal was trimmed past what it lacks (after a publish: the own trim follows the best peer's LAC) or on a refusal other than Fenced, Mismatch, Gap, Full or Broken. None of these ends the epoch: each landed append resets the unknown streak, and the epoch ends only on `Fenced`, an own-copy refusal or `max_unknown` unknown appends in a row (no peer answering).

So a node can run for hours with new entries on two copies. If the writer's zone is then lost while that epoch is open, the close gets no seal quorum (one replica answers) and the node's `ebs` shards stay unwritable until the failing peer returns; if its disk is gone, for good.

## What already exists

- `QuorumLog::open_epoch`: `close_earlier` (an ended epoch of this process is sealed and closed), then `choose` (rendezvous over live candidates, one zone each, not the writer's; incarnation calls, at most `MAX_ASKS`; peers refusing an incarnation call are held out 60 s), then the register `open` CAS.
- `send.rs`: per-slot `through`, `lost`, `fenced`, `retry_at`, `busy`; `end()` pushes the epoch to `Live.ended` and backs off the next open (doubling to a minute).
- The committer: an `Appended::Unknown{end: true}` fails its window (`fail_all`) and tracks it; the next window reopens.
- Ended epochs stay tracked until published; U1 forgets complete closed epochs; the register's bound is 64 epochs (`Full` makes the log terminal), with a warning at 48.
- A takeover reads a closed epoch's `[trim, L]` from any one replica holding it; only an open epoch needs a seal quorum.

## Decisions

### R1. Trigger: a peer behind for `roll_after`

Each peer slot gains `behind_since: Option<Instant>`: set when an append lands (own + the other peer) while this slot's `through` is below the landed ordinal, cleared when the slot reaches it. One rule covers a down peer, a hung one, repeated `Full`/`Broken` refusals, a lost slot and a peer that is merely too slow. A slot behind for `roll_after` is failing. `roll_after` is a new dynamic persisted setting, built as `serverless.wal.node_log.quorum.roll_after_seconds` (0..600; 0 never rolls; see As built (R-b)). Its default is decided by the stall measurement in R-b (the switches rule): 30 s if the measured stall shows no downside worth a switch, else 0. Built: 30 s.

### R2. Prepare the new set before ending anything

When a slot is failing, after an append that landed with the unknown streak at zero (no pending entry straddles the roll), and at most once per `roll_after` (a check that finds no set waits that long again):

1. Refuse to roll when the log is deposed or terminal, when the register held at least the warning count of epochs at the last read (48), or when the last open was less than `roll_after` ago (a floor of one roll a writer per `roll_after`, for both causes).
2. `choose` a full set with the failing peer excluded (always), and nodes rolled away from in the last `roll_cooldown` excluded unless that leaves no full set (then only the current failing peer stays excluded). `roll_cooldown` is ten times `roll_after` (not a separate setting). The incarnation calls run here, rate-limited by step 1's floor, not on every append. The remaining peer keeps its slot index (its thread is free; the failing peer's slot may still have a call out until the transport times out).
3. No full set answers: no roll; counted (`roll_skipped_no_set`); writes go on with two copies.
4. A full set answers: the current epoch is ended without backoff (a roll is not a failure), and the next append's open uses the prepared set (its register `open` CAS, after `close_earlier` closes the rolled epoch with own + the remaining peer). If that open fails anyway, today's open path and backoff apply.

### R3. The committer learns of the roll without failing a window

The append that triggered the roll answers `Landed` and carries `rolled: true`; the committer settles it as landed, then clears its current epoch so its next window opens the new one. The rolled epoch stops being written (`EpochState.writing` false), so U1 can forget it once complete. No window fails and none is resent.

### R4. What a roll fixes, and what it does not

- After the roll the rolled epoch is closed at `L`: own and the remaining peer hold every entry to `L` (the close's recovery fills either from the other). A takeover after a later loss of the writer's zone reads it from the remaining peer alone; no seal quorum is needed for a closed epoch. New entries go to three copies.
- Exposure left: if own and the remaining peer are both lost before the rolled epoch's runs are published, those entries are lost unless the writer's disk comes back. That is no worse than without a roll and is bounded by time to publish, not by how long the peer stays down. Re-replicating the closed epoch to the new peer is not built (it would name a new replica for a closed epoch: fragments, the ADR's machinery).
- Idle writers: a roll fires on the append path only. An idle node whose open epoch has a failing peer is still blocked after a zone loss (the takeover must close that open epoch and gets no seal quorum). Amended by R-c: the committer's upkeep rolls an idle epoch.
- The returning failing peer holds an unsealed prefix of the rolled epoch; the reader takes the closed `L` from the register and reads holders only, and U2 forgets it once the register drops the epoch.

### R5. Why this needs no fragment change, mark or model check

ADR 0901's in-epoch replacement copies the unpublished tail to a replacement and CASes a new fragment at the lowest unacked ordinal. It needs fragments (`Fragments(n)` is refused by close and the reader), a register mark before the seal (D10) and a model check of "ensemble CAS racing a close". A roll changes no fragment: it is today's end, close and open path, started on purpose. A takeover racing it is any takeover racing an open (seal quorums intersect; a close already closed by another closer counts as done). In-epoch replacement stays the long-term design. ADR 0901's Q7 as-built note and slice 4's U4 are amended with R-b.

### Costs

A roll makes, on the register's store (S3 under `BlobState`): 2 GETs (the close's read and `close_earlier`'s re-read) and 2 conditional PUTs (the close and the open; forgets ride the open), plus up to `MAX_ASKS` incarnation calls and the close's seal and recovery calls. At most one a writer per `roll_after`; zero when no peer fails. The appends waiting meanwhile stall for the close and the open under the log lock: measured in R-b (p99, provisional), likely 100 to 300 ms by measurement 2's close times.

## Acceptance criteria

- AC-1: with one peer down (fails at once) and, separately, one hung (answers after its timeout), a writer rolls within `roll_after` of the peer falling behind plus one append; the next epoch's peers exclude it and include a live candidate in a zone other than the writer's and the remaining peer's; no window fails across the roll, with appends queued during the close.
- AC-2: after a roll, a takeover replays every acked record of both epochs: after a crash; after the writer's zone is lost with the failing peer still down (the rolled epoch read from the remaining peer alone); after the failing peer returns holding its unsealed prefix.
- AC-3: no candidate outside the writer's and the remaining peer's zones: no roll, `roll_skipped_no_set` counts, writes go on.
- AC-4: the replacement refuses its incarnation call: no roll, nothing ended, writes go on.
- AC-5: a node rolled away from is not picked again within `roll_cooldown` while another full set exists; after it, it can be; the current failing peer is never re-admitted.
- AC-6: `roll_after_seconds` 0 never rolls; the setting is dynamic, persisted and validated (0..600; amended from `roll_after_millis`, see As built (R-b)).
- AC-7: no roll within `roll_after` of the last open; no roll at 48 or more register epochs; a deposed or terminal log never rolls.
- AC-8: a roll makes exactly 2 register GETs and 2 conditional PUTs on a counting `StateStore`, and no request on the node log's store.
- AC-9: the rolled epoch becomes complete and is forgotten after a publish (U1); after many rolls with publishing, no `Full` and no false depose.
- AC-10: a takeover racing a roll replays every acked record.
- AC-11 (R-b): the stall a roll adds is measured (p99 of appends queued across it, provisional) and RESULTS or this spec records it with the default chosen.
- AC-12 (R-c): an idle writer whose epoch peer is gone from the live leases for `roll_after` has the epoch rolled and closed by the committer's upkeep with no write, at two register reads and one write; the next window opens on a set without that peer; a takeover with the writer's zone and that peer both down replays every acked record.
- AC-13 (R-c): a peer left short of its mark for `roll_after` with its lease live rolls an idle epoch the same way.
- AC-14 (R-c): with no replacement answering, the idle epoch stays open, `roll_skipped_no_set` counts once a `roll_after`, and writes land in it.
- AC-16 (R-d): after a roll past a failing peer, the next publish pass publishes every held shard with unpublished writes once, a refresh `-1` shard included; a pass with no roll since forces nothing and makes no request; with `serverless.wal.node_log.quorum.publish_on_roll` off a roll forces nothing, and turning it on forces only at a later roll.
- AC-15 (R-c): no roll and no request while every peer is live (one slow peer caught up included); a lease seen back restarts the wait; `roll_after` zero never rolls; a queued window leaves the epoch to the append path.

## Sub-slices

- R-a: writer: `behind_since`, roll checks and prepared pick, no-backoff end, `Appended::Rolled` and the committer's reaction, cooldown, `QuorumConfig.roll_after`, stats (`rolled`, `roll_skipped_no_set`, `roll_skipped_bound`); rig tests AC-1, 3 to 5, 7 to 10, AC-2 in the rig.
- R-b: node: persisted setting, booted test after a roll, stall measurement and default (AC-11), ADR 0901 Q7 and U4 notes, compatibility notes.

## As built (R-a)

- R1: a slot's watch is `(since, mark)`, not a bare time. When an append lands while the slot lacks it, the watch starts with that ordinal as its mark; once the slot holds its mark the watch restarts from the next landed append. A bare "behind when an append lands" time never clears for a healthy peer that answers a little after the faster one at every append, so it would roll a healthy set; with the mark, only a peer that stays short of one entry for `roll_after` is failing.
- R3: the triggering append answers a separate `Appended::Rolled` rather than `Landed{rolled}`; the committer settles it exactly as `Landed`, then stops writing the epoch and clears its current one.
- R2 step 2: a candidate that refuses its incarnation call is passed over for 60 s, as an open passes it over; the cooldown's second pass (nodes rolled away from lately) applies only when no other candidate answers.
- R2 step 1: "last open less than `roll_after` ago" holds structurally as well, since the watch belongs to the epoch and starts after its open. The bound check counts the register as last read (an open or a forget). "Unknown streak at zero" needs no check: a landed append means every entry below it is on the own copy and the acking peer.
- R1: a slot whose thread still holds a call from an earlier epoch (busy, nothing sent in this one) is not watched. The replacement takes the failing peer's slot index, and a hung peer's call can stay out until the transport times out; without this a healthy replacement would be rolled away after `roll_after`.
- R2 step 4: the prepared set is kept until an open succeeds (a failed open retries it) and used only while younger than `roll_after` with every peer still a live candidate; otherwise the open chooses again and asks fresh incarnations. Within `roll_after` a fresh set's incarnations are reused: a peer whose replica was rebuilt while keeping its lease answers `WrongIncarnation`, counts as lost, and is rolled away again later (one extra roll).
- R2 step 2: the incarnation calls run under the log's lock, so they stop at `MAX_ASKS` or once `ack_timeout` has passed since the check began; one call in flight can still run to its transport timeout, as in an open. R-b's stall measurement includes this.

## As built (R-b)

- R1: the setting is `serverless.wal.node_log.quorum.roll_after_seconds` (dynamic, 0..600, 0 never rolls), in seconds rather than milliseconds so its range has no hole (the settings registry bounds a value by min and max only). The writer crate's `QuorumConfig::default` keeps `roll_after` zero; the node reads the setting at each settings read. Node stats show `rolled` and `roll_skipped` (`no_set`, `bound`) under the `writer` member of `serverless_quorum_log`.
- Default 30: two independent reviews of the measurement below both chose 30 s (no cost while every peer keeps up; one short stall per roll; leaving it off keeps a two-copy epoch open for as long as a peer stays down, where a zone loss leaves the node's `ebs` shards unwritable; 30 s rides out GC pauses and brief blips that 1 s would roll on; rolls are bounded per writer by the floor, the cooldown and the 48-epoch stop).

### Measurement (AC-11)

`roll_stall` in crates/writer/tests/it/quorum_log/measure/roll.rs, run in release on 2026-12-09, provisional (sandbox disk, emulated peers and register): 8 closed-loop writers, peers a jittered 2 ms away, register GET 10 ms plus up to 5, PUT 20 ms plus up to 20, `roll_after` 1 s, `ack_timeout` 2 s; a second in, the epoch's zone-b peer goes down or hangs (answers after 10 s). Five runs of each:

| Failure | Rolled after the failure | Ack p99 before | Ack p99 on two copies | Acks around the roll | Their p99 (max) | Failed commits | Register calls |
|---|---|---|---|---|---|---|---|
| down | 1004 to 1013 ms | 8.7 to 10.0 ms | 10.6 to 16.1 ms | 84 to 101 | 86 to 108 ms (86 to 108) | 0 | 2 GETs, 2 PUTs |
| hung | 1007 to 1018 ms | 8.2 to 9.3 ms | 12.3 to 14.1 ms | 89 to 136 | 78 to 103 ms (78 to 103) | 0 | 2 GETs, 2 PUTs |

An earlier run of the same ten gave around-the-roll p99 of 81 to 109 ms, also with no failed commit. A roll is one stall of about 80 to 110 ms on the appends queued across it, under the log lock: almost all of it the two register GETs and two conditional PUTs at the emulated latencies (the close's seal and recovery take a few round trips at 2 ms), so with real S3 it scales with those requests' latency. With about 100 acks around a roll, p99 is close to the maximum. Not measured: a candidate that hangs on its incarnation call (bounded by `MAX_ASKS` and `ack_timeout`, plus one call's transport timeout), a flapping peer, real S3 register latency, many writers rolling at once.

## R-c: idle writers roll from the upkeep (decided 2026-12-14, 2 design reviews agreed)

- Trigger, on the committer's upkeep tick (leases only, no request): a peer slot of the epoch being written is failing when its node has been missing from the live candidates for `roll_after` (per-slot `missing_since` in the epoch, reset when it reappears), or its `behind` watch is older than `roll_after` (a hung peer keeping its lease, or an append-path roll due when the node went idle). Every R2 step 1 gate holds: `roll_after` above 0, not terminal, `opened_at` and `roll_checked` floors, below the 48-epoch bound. Skipped on a tick where a degraded return is due.
- Sequence: prepare() under the log's lock only (incarnation calls, no S3; the committer lock is not held, so new windows queue, and an append arriving meanwhile waits at most as behind an append-path roll: `ack_timeout` plus one transport timeout); no set -> `roll_skipped_no_set`, the epoch stays. With a set: committer lock then log lock, re-check idle (no window queued, not flushing, current is the epoch, same epoch live); end it as a roll (`ended`, `prepared`, `rolled_from`, counters `rolled` and `rolled_idle`), let the committer lock go and close it at once (`close_ended`). Busy at the re-check: the prepared set and a held roll go to the append path.
- Cost: no request while every peer is live. The idle close: 2 register reads (the open does not keep its read) and 1 conditional write, plus seal/recovery calls to own and the remaining peer; the next open costs any open's. Incarnation calls at most MAX_ASKS.
- Residual: a peer caught up, hung and keeping its lease is not seen while idle. The rolled epoch's two-copy tail stays deferred (fragments; bounded by time to publish), both reviews agreed.
- Reviews: A and B both chose this over ending without a prepared set (refuses writes the old epoch could ack), pinging idle peers (requests on idle nodes) and doing nothing (zone-loss wedge stays). Both: prepare outside the committer lock.
- As built: a gone peer is replaced before a short one (the replacement needs the other peer live); an append's watch clears the missing times, so a peer gone before a busy spell is timed afresh. The idle check runs only while the committer has no window queued or being written, before and after the replacement's incarnation calls. A window that comes in meanwhile leaves the epoch to the append path, whose watch rolls it after `roll_after` of appends (the prepared set is kept for the open while fresh). The close makes two register reads (the open does not keep its read) and one write. Code crates/writer/src/log/quorum/idle_roll.rs and `NodeLogCommitter::idle_roll_upkeep`; stat `rolled_idle` beside `rolled_held`.

## R-d: publish after a roll (decided 2026-12-15)

R4 said the rolled epoch's two-copy exposure is bounded by time to publish. That holds for the default 1 s refresh, but not for an index with `refresh_interval: -1` (it publishes by operation count or release only, and the 429 bound exempts it) or a long interval: its rolled entries can stay on own and the remaining peer for as long as the shard stays quiet.

- After a roll past a failing peer (the `rolled` count: the append path's rolls and the upkeep's idle rolls; held-bytes rolls and returns from a degraded epoch keep three copies and are not counted), the next publish pass notes every held shard on the quorum log (S3-log shards have no entry in a rolled epoch) with writes no register commit holds, and the pass after notes again (a write the rolled epoch acknowledged may settle in its slot after the first noting read it), and publishes each at once, whatever its refresh interval: its staged commit when that holds every acknowledged write, else in full, `flush_threads` at once. A shard leaves the list once a publish of it went through, or it is gone or released; a failed one (copies short) is tried at each pass. New writes after that publish follow the shard's own interval again.
- Setting `serverless.wal.node_log.quorum.publish_on_roll` (dynamic, default true). Default on, decided by a tie-break, not by a measurement: this is a durability fix for acknowledged writes, not a trade-off of speed, so the rule's "measured with no downside" is replaced by the pinned costs below; it restores what `ebs` promises for acked writes (three copies until published); its cost comes only after a failure-driven roll (at most one a `roll_after` a node, then one publish a shard holding writes); a pass with no roll since makes no request (role test).
- Searchability: a forced publish makes a refresh `-1` shard's writes visible to searches, as the operation-count publish already does (compatibility **Differs** line).
- Stats: `serverless_quorum_log.writer.unpublished.after_roll` {`forced`, `published`, `failed`, `waiting`}.
- Not covered: a roll skipped for want of a set (`roll_skipped_no_set`) leaves the open epoch on two copies and forces nothing; an epoch ended with an unknown outcome (it may also leave entries on fewer than three copies) does not force publishes; copying a closed epoch to a third replica (ADR 0901 fragments) stays the long-term design.
- Code: crates/node/src/writer/committers/roll_publish.rs, step in `publish_due`; role tests crates/node/tests/roles/writer_ebs_roll.rs.
- Reviews: two independent reviews both chose this (one with the fragment copy kept as the long-term design); they split on the trigger (every closed epoch holding unpublished runs vs the `rolled` count) and the default; a tie-break chose the `rolled` count (closed epochs with unpublished runs also follow held-bytes rolls on healthy nodes, which would force publishes that buy nothing and defeat `-1`) and default on.

## Design reviews

Two independent reviews of the draft (2026-12-09), each briefed with the draft, the ADR, slices 3 and 4 and the code: both "accept with changes", no conflicts. Folded in: the draft's premise that `lag_entries` marks a peer lost was false (only a trim past it or a refusal does), so the trigger is a per-slot "behind since" time covering down, hung, refusing and slow peers; the draft's reuse of `Unknown{end}` would fail a window, so the triggering append answers `Landed{rolled}`; the new set is chosen with incarnation calls before anything ends (an open failing after a roll would stop writes that were landing); the failing peer is always excluded (rendezvous would pick it again); a floor of one roll per `roll_after` and no roll near the register bound (`Full` is terminal); a deposed or terminal log never rolls; the rolled epoch's two-copy tail is readable from one replica once closed (the draft's R3 was wrong), exposure bounded by time to publish; re-replication deferred (it needs fragments); idle writers listed as not fixed; costs in S3 terms; the default waits for a stall measurement.
