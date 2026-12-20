# Writing a staged commit before the writer's tail keep drops records

Status: decided on 2026-12-09 after two design reviews (both "accept with changes", option A, changes compatible, no tie-break; see Design reviews). A follow-up of [ebs-refresh-gate](../ebs-refresh-gate/RESULTS.md).

## Problem

The writer keeps acknowledged records for readers (`TailKeep`, crates/node/src/tail_keep.rs) until a **register write** holds them: up to 20,000 records or 16 MiB a shard, and 256 MiB a node. Past a shard's bounds it drops that shard's oldest records; past the node's bound it refuses the incoming records of any shard (the newest). With commit staging on (the default), routine publishes stage commits and do not write the register; only the checkpoint pass (`WriterRole::checkpoint_staged`, every staged commit older than `serverless.wal.node_log.commits.checkpoint_millis`, default 60 s) or a refresh that falls back to a synchronous publish writes it. So a shard acknowledging more than about 333 records of 200 bytes a second (20,000 / 60 s; fewer for larger records, by the 16 MiB bound) drops records from the keep before its checkpoint, in every copy-gate mode. Measured (RESULTS of ebs-refresh-gate, emulator, provisional): at about 528 acked a second, 760 to 2,880 records dropped in 90 s, refreshes fell back to synchronous publishes, and a non-owner node's view lagged 19 to 20 s at p99. Under `enforce` with a holder short, the fallback publish fails `CopiesShort` and readers stay refused the gap.

## Options

- A. **Pressure flush.** The keep tells the writer when a shard's kept records or bytes pass a fraction (say 3/4) of its bound; the checkpoint pass then writes that shard's staged commit whatever its age (`flush_staged`, no upload: the staged commit is already uploaded), and the keep lets go of what it holds. Also, when the node's kept bytes pass 3/4 of the node bound, the shards holding the most kept bytes are flushed the same way until under. One register PUT (under the gate when it is on) per fill of 3/4 of the bound, so requests scale with acknowledged records, bounded at one a shard per checkpoint tick; zero for a shard under the bound, as now.
- B. **A larger record bound** (for example 100,000, the reader's `TailHeld` bound). Moves the rate threshold up (about 1,250 records a second at 60 s) at the cost of memory (16 MiB and 256 MiB bounds unchanged, so only small records gain). No new requests.
- C. **Write back-pressure** when the keep would drop: refuse or slow writes. Changes the write path's contract; the earlier spec left it to its own decision.
- D. **A shorter default checkpoint.** More register PUTs for every staged shard, idle ones excepted, whatever its rate.

Proposal: A, with B left as is and C, D out. A costs requests only for shards that would otherwise drop, and those shards already pay a fallback publish (upload plus register PUT) for each refresh after a drop.

Also considered and rejected: letting the keep release records once a staged commit reaches subscribed readers (`CommitSink`): readers that open from the register (a cold open, the writer unreachable, a takeover) would miss them.

## Decisions

- P1. The keep reports pressure through one `TailSink` method computed under one keep lock: the shards whose kept records exceed 3/4 of `shard_records` or whose bytes exceed 3/4 of `shard_bytes`, and, while the node's kept bytes exceed 3/4 of `node_bytes`, further shards by kept bytes, most first, until the sum taken would bring the node under 3/4. The 3/4 fraction is a constant.
- P2. Each publish pass (about 1 s), after the lazy pass and the age checkpoint, takes the pressed shards, at most `flush_threads` at once: a shard whose staged commit covers enough that the keep would fall under 3/4 has it written whatever its age (`flush_staged`, no upload), through the same handling as the age checkpoint (gate, a short commit stays staged, other errors fall to a full publish); a shard with no staged commit, or one whose staged commit would leave it pressed, gets a full publish (`publish_shard`, not routine: upload plus register write), the cost of one refresh fallback, on the pass thread.
- P3. Cost: at most one register write per staged commit (each already paid its upload) or one full publish per pass for a pressed shard, never more than running without staging; a shard under 3/4 and an idle index make no request. Requests scale with acknowledged bytes and are bounded per shard per pass tick.
- P4. Ceiling (derived, not measured): drop-free needs rate × (pass tick + gate + register latency) < 1/4 of the bound, about 2,500 to 3,000 records of 200 B a second with a fast gate, about 1,600 with a 2 s gate, and about 3 to 4 MB/s by the byte bound. Under `enforce` with copies short or slow, or above the ceiling, records still drop (only write back-pressure, option C, prevents that). The 19 to 20 s visibility stall in the earlier RESULTS is a separate, unexplained issue, not claimed fixed here.
- P5. Switch `serverless.wal.node_log.commits.pressure_flush` (dynamic, boolean). Its default is decided by two reviews after the measurement: on only if drops fall, write p99 does not regress, visible p99 does not regress, and S3 requests weighted by price are no higher than today's cell (fallback publishes included). (Amended 2026-12-10 by the second decision's three reviews: the principle is no extra S3 requests, not no extra PUTs; it was "total PUTs a second".) Stats under `serverless_tail`: `pressure_flushes` and `pressure_publishes`.
- P6. Measurement: the 1,000-a-second `everywhere` cells of ebs-refresh-gate (off, enforce, slow holder) with the switch off and on, plus a cell with no client refreshes; report drops, visible p50/p99, the reader's refusals, fallbacks, total GETs and PUTs a second, write p99.

## Acceptance criteria

- AC-1: unit: pressure by records and by bytes for a shard; node pressure picks the most kept bytes first until under 3/4; under the thresholds nothing is pressed.
- AC-2: a writer role with staging: a shard pressed by records has its staged commit written by the next pass with no upload, well before its checkpoint age, and the keep drops nothing; a shard under the threshold is not written early.
- AC-3: a pressed shard with no staged commit (refresh interval -1) or with large records past 3/4 of the byte bound gets a full publish and the keep drops nothing.
- AC-4: under `enforce` with copies short, a pressed flush stays staged, and inside the gate's backoff no gate round and no store request is made.
- AC-5: on the metered emulator: one register write per pressure flush, none for a shard under the threshold, none for an idle index.
- AC-6: switch off: today's behaviour (the same tests with the switch off); turning it off stops pressure flushes at the next pass; stats count.
- AC-7: the P6 measurement runs, RESULTS records it, provisional, and the default follows by two reviews.

## As built

- P1 refined after the code reviews: what the shards pressed by their own bounds let go of counts toward the node first, and a shard taken for the node is pressed only through as much of its oldest records as brings the node under (all of it for every shard but the last taken), so a staged commit can relieve node pressure too.
- P2: full publishes run on the pass's bounded threads like the flushes, at most `flush_threads` at once, not one at a time on the pass thread. Before a full publish the pass asks the keep again whether it still holds what must go (a refresh may have published meanwhile), and skips the shard while its copy gate is not ready (short or backing off), so it neither quiesces nor snapshots it every pass. A forced flush that finds the publisher's staged commit dropped while the shard still counts as staged publishes in full.
- P5: the counters count register writes that landed, not attempts. A shard both due by age and pressed is tried by both steps in a pass; when short, the second try is inside the backoff and costs nothing but a second failure message.
- The switch defaults to false: two decisions (RESULTS.md) kept it off; the second waits for an open-loop rerun with its rules written there.

## Design reviews

Two independent reviews (2026-12-09), each given the draft and the code: both chose A and "accept with changes". Folded in: the node bound refuses the newest records, not the oldest; a flush frees only up to the last stage, so a pressed shard with no staged commit or a lagging one (refresh interval -1, large records, stretched publish age) needs a stage or a full publish (one review: treat it as due for a routine stage then flush; the other: a full publish; both cost one upload plus one register write, the full publish is taken as it needs no second step); `flush_staged` called directly, not the age check; pressure through one `TailSink` method under one lock; node pressure flushes the largest until under, bounded by the pass's threads, no fixed limit; the cost bound and the derived ceiling stated; drops remain under enforce-short and past the ceiling; the visibility stall not claimed; the switch kept, default by measurement with request and visibility conditions; more acceptance criteria (bytes, node pressure, no staged commit, backoff, metered requests, switch) and measurement cells (no client refreshes, slow holder). Option B left: `size()` counts only id and source bytes, so a larger record bound grows uncounted memory.
