# Drain and AZ-loss re-copy time

## Serves

[ADR 0900](../../adr/0900-ebs-mode-with-pluggable-state-shard-copy-and-log-durability.md), and item 6 of the EBS plan (/mnt/project-files/design/ebs-plan.md): "the time to re-copy after an AZ loss can only be priced (measured), not removed." The item lists parallel GETs for holder copies, repair pacing apart from reader pacing, optional warm spares, and a measurement of AZ-loss re-copy time.

## Where things stand

- A holder answers copy confirmations on its own transport lane: `serverless.copies.confirm.workers` (4) workers, `serverless.copies.confirm.queue` (64) queued, busy past that (`boot/copy_confirm.rs`).
- One confirmation copies the runs its set lacks one after another, one ranged GET a run, runs of touching files up to 16 MiB (`local_copy/held.rs` `copy`, `held_runs.rs`). So at most 4 holder GETs are in flight a node, one per worker.
- Every holder copy goes through one `RelayCopier` and one pace, `indices.replication.max_bytes_per_sec` (`-1`, the default, takes `indices.recovery.max_bytes_per_sec`, 128 MiB/s when unset) (`local_copy.rs` `holder_pace`, `set_rates`). A writer's per-publish delta, a drain's whole commit and a repair walk's whole commit share that lane and that pace.
- A repair walk (`ebs_repair/walk.rs`, behind `serverless.copies.repair`, default `off`) and a drain (`ebs_drain`) ask `node_concurrent_outgoing_recoveries` (8) shards at once, through `ShardGate::keep`. Each ask's deadline is `started + bytes / replication rate`, capped at 60 s (docs/specs/ebs-confirm-timeout); at 128 MiB/s the cap leaves 50 s past the 10 s round, about 6.2 GiB a holder a commit if one copy had the pace to itself; with 4 workers sharing it, about 1.5 GiB. A timeout is not a ceiling: pins and copied files survive it, and the next ask copies only what is not on disk.
- The repair walk has its own writer-side `CopyGates` (`ebs_repair/gate_copy.rs`), so contention is on the holder only. It runs only in hybrid mode (`regional` and `serverless.copies.repair: hybrid`); EBS-only still answers 501.
- `indices.recovery.max_bytes_per_sec` already paces a reader's own local copies, on a pace of its own.
- The confirm request carries no deadline. A holder starts a queued ask whose writer already gave up and runs it to the end. After a zone loss a writer's ask to a new holder is a whole list too (`copy_gate/plan.rs`).
- The request decoder refuses any flag outside `OVER|NAMED|RELEASE`, so a new flag sent to an older holder is refused as malformed.
- After a zone is lost, every surviving holder is asked to copy many whole commits at once, by many repair coordinators (one a dead node id), while writers of active shards keep asking for their per-publish deltas. A gated publish (`enforce`) then waits behind repair copies on the lane and the pace. Under `observe` it waits the same way, up to its deadline, then publishes anyway.
- Nothing measures how long a zone's copies take to come back, or what a repair does to gated publishes meanwhile.

## Options for review

**R1. Parallel GETs within a holder copy.**
- (a) A confirmation copies up to `k` of its runs at once on a bounded per-node pool of copy threads; the pace stays one per node. `k` and the pool from a stock name: `indices.recovery.max_concurrent_remote_store_streams` (stock: streams to the remote store open at once while a remote-store index recovers; default 20) as the node's bound on holder GETs in flight, and `indices.recovery.max_concurrent_file_chunks` (stock default 2) as one confirmation's share. Claims are per run already, so two confirmations never fetch the same run.
- (b) More lane workers only (`serverless.copies.confirm.workers`). No code; a whole-commit copy still runs one GET at a time, and each worker holds a thread and a copy buffer.
- (c) Nothing until the measurement shows first-byte waits matter. A run is up to 16 MiB, so a big commit's copy is mostly paced bytes, not waits; a small shard's many small runs are mostly waits.

**R2. Repair and drain copies apart from per-publish copies.**
- (a) A flag on the confirm request, `BULK` (a drain or a repair walk asks), and two queues on the holder: per-publish confirmations on today's lane, bulk ones on a second lane with its own workers (`serverless.copies.confirm.bulk_workers`, default 2) and its own pace. The pace maps to stock's split: stock paces peer recoveries (what repair and drain are) with `indices.recovery.max_bytes_per_sec` and segment replication (what a per-publish copy is) with `indices.replication.max_bytes_per_sec`. So bulk copies take the recovery rate and per-publish copies the replication rate, each its own `RatePace`. The node's disk and network then see up to the sum; stock has the same sum.
- (b) One lane, a priority queue: per-publish first, bulk only when no per-publish confirmation waits; one pace. A long bulk copy already running still holds its worker and the pace.
- (c) Leave them shared and size the lane.

**R3. Warm spares.**
- (a) `index.serverless.copies.spare` (and `serverless.copies.spare`, default 0, dynamic): the writer's gate asks `min + spare` holders, the rule still counts `min`, and the spare is best effort (asked in the same round; its refusal or timeout does not short the publish). A zone loss then leaves shards already at `min`, with no copy before they count. Cost per spare: one more holder's disk, its GETs (one a run a publish), and in EBS-only mode its cross-zone bytes.
- (b) Spares kept by the repair walk only (after a loss, copy to `min + spare`). It does not remove the copy before shards count again, which is the point.
- (c) Not built: `index.serverless.copies.min` one higher does the same with the publish waiting for it.

**R4. The measurement.** An ignored release test over the S3 emulator with latency (as the refresh-gate and quorum rigs): 3 zones, holders in each, shards of a few sizes (many small, some of 1 to 4 GiB), copies confirmed under `enforce`; then a zone's nodes stop. Report, per setting cell: time until every shard counts again (repair walk on, `hybrid`), GETs and bytes, and the p50/p99 of gated publishes of active shards during the repair. Cells: today's code; R1; R2; R1+R2; spare 1. A per-stream bandwidth cap in the emulator (a GET streams at most `x` MiB/s), since S3 serves one stream at tens of MiB/s and the emulator at memory speed; without it R1 cannot show a gain.

**R5. Order.** Measurement rig first (R4 on today's code), then R2, R1, R3 in that order, each measured against the previous cell, each default chosen by two reviews from the rows.

## Decisions

Two design reviews, then a tie-break on R2 (the reviews split between (a) and a variant of (b)); R1, R3, R4 and R5 agreed. The first draft's 6.2 GiB, "never fetch the same run" (claims are on exact extents; differently shaped overlapping runs can be read twice, as ebs-holder-copies says) and the omissions above were the reviews' corrections.

- **R1: built only if the rig shows a gain.** At 128 MiB/s two or three S3 streams fill the pace, and after a zone loss the lane already runs 4 GETs a node; parallel runs help small shards' first-byte waits and one large drain copy. If built: a confirmation's share is `indices.recovery.max_concurrent_file_chunks` (stock: per-recovery parallelism, default 2), the node bound a `serverless.` setting (stock's `max_concurrent_remote_store_streams` bounds one recovery, not a node); siblings cancelled and joined on the first failure, `kept` checked after all runs, buffers reserved per pool thread, a thread waiting on a claim holds no pool slot; GETs and bytes exactly today's.
- **R2: the tie-break's hybrid.** A `BULK` flag set by the drain and the repair walk; a second lane (`serverless.copies.confirm.bulk_workers`, default 2, and `serverless.copies.confirm.bulk_queue`), so a bulk backlog takes no per-publish worker or queue slot. ONE holder pace, `indices.replication.max_bytes_per_sec` (the holder's total, as today), with two classes: per-publish copies take bytes first, bulk copies the rest with a floor of a quarter of the rate so repair always moves, also capped by the recovery rate when one is set. Bulk is checked between runs (at most 16 MiB each). `keep()`'s window uses the bulk floor rate. Rejected: a second pace (X) lets a node write about 256 MiB/s at the defaults, double a gp3 baseline, moving the queue into the disk where nothing orders it, and sharing the reader's recovery pace splits it with the node's own rebuild; strict yield on one lane (Y) still hands bulk workers most of the bytes and can starve repair. Both lanes enter `Activity` in `Holder::confirm`, so the drain barrier covers everything in flight unchanged.
- **Request deadline: yes** (review A and the tie-break; review B named the duplicate asks it prevents). Sent as milliseconds remaining, counted from arrival, so clock skew never drops a wanted ask. An ask whose deadline passed while queued is dropped when taken from the queue, with zero GETs; a running copy is not stopped (its files are the next ask's base).
- **Wire compatibility:** the new flag and the deadline are sent to every holder until it refuses them (as built; the first wording said only to a holder known to read them); on a malformed refusal the asker resends once without them and remembers that holder (one round trip, no GETs). An older holder treats the ask as today's.
- **R3: (a), default 0, built last.** The spare in a zone other than the counted holders; the round returns when `min` confirm, a slow or refusing spare changes no verdict and adds no latency; releases reach the spare; shedding drops spares first. Cost per spare: one holder's GETs a publish (about +1.9, provisional), its disk, and cross-zone bytes in EBS-only.
- **R4: yes, scaled down.** Shards of 16 to 256 MiB on the fs store or generated blobs (not GiB in RAM), with the ratios kept by a slower pace: per-GET first-byte latency, a per-stream cap, and a node byte cap (the disk/egress baseline), else extra rate looks free. Per cell print the floor `lost bytes / (survivors x pace)` beside the time, the grace and lease time apart, GETs, bytes, Busy refusals, whole resends, dropped expired asks, gated-publish p50/p99 during the repair, repair progress under steady publish load, and any `keep()` that timed out while its copy ran. All provisional.
- **R5: the rig on today's code, then R2 with the request deadline, then R1 if the rows justify it, then R3.**

## Finding from the rig, and its fix

The first rig run (RESULTS.md) found that the copies are not what makes a zone's repair slow. A lost node's repair walk reads its holdings record's 1,024 chunks one after another, then reads them again in its clear: about 2,048 register reads a lost node, at the object store's 20 to 30 ms each, about 55 s before and after copies that take 0.6 to 4.4 s at the rig's pace.

- **R0, built first, with no switch:** `Holdings::read_lines_of` (and `read`) and `Holdings::clear_chunks` read chunks 16 at a time (`holdings/each.rs`), with one read a chunk as before: the same requests in less time, so no switch (no downside, no switch). Lines are visited in the order reads end; a clear judges and deletes each chunk on the calling thread as its read ends, and returns the chunks it kept in chunk order. The first error stops the reads not yet started. Memory: one read buffer a reader (16) and at most 16 chunks waiting.
- Not changed: the count of reads (a record with few shards still costs 1,024 reads a pass). An index of non-empty chunks is a possible later saving.

## As built

- **Slice 2a: the deadline and the bulk mark on the wire.** Request flags `DEADLINE` (8, milliseconds as a vlong after the name) and `BULK` (16); refusal `Expired` (code 9). The transport server records when a request's frame came off the wire and when a worker took it; `oss_transport::server::waited()` gives the handler that wait, on the lane or the shared pool alike. `Holder::confirm_after` answers `Expired` before any copy, record write or in-flight count when the wait reached the deadline, and counts it (`Activity::expired_count`); a release is applied however long it waited. The gate sends the time left until its own deadline (at least 1 ms) on every ask, and the bulk mark on `keep()`'s asks (the drain's and the repair walk's). Every holder is sent them until it answers the old holder's "malformed copy confirm" failure; the gate then asks it again at once without them, remembers its process (ephemeral id, at most 1,024 processes, oldest forgotten), and sends it none from then on (`older_asks` in the gate's stats). A restarted process is a new id and is tried with the flags once more. A release carries neither. The holder still copies bulk and per-publish asks on one lane and one pace: slice 2b adds the second lane and the two-class pace.

## Acceptance criteria

- AC-1: The rig (an ignored release test) prints, per cell and repeat, re-copy time and its ratio to the floor, grace and lease time apart, GETs, bytes, Busy refusals, whole resends, dropped expired asks, and gated-publish p50/p99 during the repair, marked provisional; run on today's code first.
- AC-2: An ask whose remaining time passed while it was queued makes zero GETs and answers a refusal; an ask in time copies as today (unit tests on the holder).
- AC-3: An older holder that refuses the new flags is asked again without them, once, and remembered; the drain and the repair walk finish against it (test with a holder that refuses unknown flags).
- AC-4: The two-class pace: with both classes busy, per-publish copies get at least the rate minus the bulk floor, bulk at least the floor, and the total never exceeds the rate (unit test on the pace with a fake clock).
- AC-5: A bulk copy runs on the bulk lane; with the bulk lane full, a per-publish ask is still taken at once (test); `quiet_for()` stays `None` while a bulk copy runs.
- AC-6: With R2, in the rig, gated-publish p99 during a repair is within the no-repair p99 plus one run's time at the per-publish share, and the repair finishes; GETs per re-copied byte within 2% of today's.
- AC-7: (if R1 is built) GETs and bytes equal today's exactly; a run failing while siblings are in flight leaves no orphan file and the pins unchanged.
- AC-8: (R3) With spare 0 every existing gate test passes unchanged; a stalled spare adds no latency to the round; after a zone loss a shard with a spare counts again with no repair copy.
- AC-9: (R0) a record's chunks are read several at once with one read a chunk, a clear keeps its chunks in chunk order, a failed read ends the walk with its error (tests); the rig's repair time falls with the same GETs.
