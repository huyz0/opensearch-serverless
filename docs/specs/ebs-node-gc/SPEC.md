# Per-node GC: a running holder lets go of what no live index needs

Status: decided 2026-12-10 after two design reviews (both chose G1 (a), G2 (a), G3 (a), G4 (a), each with fixes; no tie-break).

## Problem

ADR 0900 section 4 lists per-node GC against live manifests and pins as housekeeping, and item 8 of the EBS plan (/mnt/project-files/design/ebs-plan.md) opens with it. Today a holder's pins go only when:
- a writer's release reaches it (the let-go after a swap that did not ask it, docs/specs/ebs-disk-weights);
- a request over a newer generation drops sets below it;
- a drain lets the shard go (docs/specs/ebs-drain);
- the shed past the high disk mark gives up an idle shard (docs/specs/ebs-disk-shed, hybrid only);
- at start, `release_deleted` looks up each held index once and lets go of shards whose index is gone (docs/specs/ebs-repair-walk W5 (a)).

Three gaps remain:
1. **A holder that stays up keeps a deleted index's pins** until it sheds or restarts. W5 recorded this and deferred a fan-out until "a real delete signal" exists. In EBS-only mode the shed is not allowed, so the disk is never freed.
2. **Holdings record lines outlive releases.** `release_held`, the let-go to empty and the shed drop pins but leave the shard's line in the node's holdings record. Only the reconcile at restart and the drain's end remove lines. A repair walk after this node's death then asks holders to keep shards this node no longer held (the rig review of R3-iii found it: a line names a shard, not a commit, and survives release).
3. **Stale sets after a writer change.** A writer that dies before its let-go leaves holders with sets below the published generation; the new writer's gate does not know them, so no release reaches them. They go at the next request over a newer generation, or the shed. Bounded per shard (`MAX_AT_GENERATION` writers' sets and one take's claim set a generation, the pins' share of the disk), so this is disk held, not growth.

## What exists

- Change stripes (`oss_meta::ChangeStripes`, 16 registers, `crates/format/src/change_stripe.rs`): every descriptor update and delete bumps the stripe its index name hashes to (creates and alias updates do not). A delete records its pending entry (`P`) first or is refused (`crates/meta/src/descriptors.rs:160`); its applied entry (`D`) is best effort, so a crash can leave `P` for good. A stripe keeps the last 256 applied changes and every unfinished delete (`P`); past 64 unfinished deletes its epoch moves on and entries are dropped. `Snapshot::unchanged_since(name, epoch, generation)` proves a name unchanged since an earlier read. The writer's index cache already relies on them, so a delete is in a stripe within its own write.
- `DrainCommits::gone_of(held)`: one descriptor GET per held index; `Gone` for an absent or tombstoned name, another uuid, or a shard not in the layout (split halves count as in it). Errors, buckets and restores keep the shard.
- `LocalCopies::release_unanswered(shard)` (refuses any shard answered since start: right at boot, useless on a running node), `held_shards()` with index names, `Holdings::apply(adds, removes)` (writes only the chunks touched).

## Questions and options

**G1. How a running holder learns of deletes.**
- (a) **Stripe watch.** While the node holds any shard, every `serverless.copies.gc.interval` it reads the stripes of the index names it holds (at most 16 GETs, one per stripe touched). For each stripe it keeps the (epoch, generation) of its last read. A held name the stripe shows changed since then (or pending delete) is a candidate, and `gone_of` looks it up (one descriptor GET per index). If the epoch moved or entries since the last read were dropped (`unchanged_since` cannot prove anything), every held name of that stripe is a candidate. The first read after start sets the marks only: the start's `release_deleted` already covered what came before. Cost: at most 16 GETs a node an interval while it holds anything (a node with nothing held makes none), plus one descriptor GET per changed held index. It scales with nodes and with descriptor changes, never with held shards or time per index.
- (b) **Periodic full check.** Every interval, `gone_of` over all held shards: one descriptor GET per held index per interval. Simple, but requests per index per period (W5's (c), refused then for "idle indices make zero requests").
- (c) **Delete-time fan-out.** The deleting node tells holders. It cannot know them: a gate's remembered holders live on the writer, in memory (W5's (b), refused).
- (d) Nothing beyond restart and shed (today).

**G2. Record lines after a release.**
- (a) **Batched removes.** Each release path that leaves a shard with no set (release_held, let-go to empty, shed, a G1 release) pushes the name onto a bounded in-memory list. The GC pass removes them with one `Holdings::apply(&[], removes)` (chunks touched only), and drops from the list any name held again before the write (a new confirmation adds its line first; its pins are checked under the pins lock before removing). A failed write keeps the list for the next pass; past the bound, the rest wait for the restart's reconcile (counted).
- (b) Remove inline on each release: a chunk write (~27 KB) per release, on the release's own thread (let-go runs on the confirm lane).
- (c) Nothing: lines go at restart (today).

**G3. Stale sets after a writer change.**
- (a) Out of scope here: bounded, freed by the next newer request or the shed; in EBS-only mode the next newer request still frees them. Revisit with EBS-only repair.
- (b) In the G1 pass, for a held shard whose newest set is older than `idle` (no ask for it since), read its register and drop sets below the published generation (the let-go's rule). Requests per idle held shard per interval: the cost (b) refuses in G1.

**G4. Setting and default.**
- (a) `serverless.copies.gc.interval` (dynamic, default `5m`, `0` off; not a stock key). On by default: its cost is a fixed few GETs a node and it frees disk the shed cannot in EBS-only mode. At 5 minutes: at most 4,608 GETs a node a day (16 stripes; a node holding few indexes reads fewer).
- (b) Default off until measured.

## Decision

Both reviews checked the claims in code. Their shared findings change the options as drafted:

- **G1: (a), the stripe watch,** with these rules:
  - **Pass 0 is the start's look-up.** The marks of every stripe a held name hashes to are taken on the reconcile thread *before* `release_deleted` reads descriptors, so a delete during or after that read is seen at the first pass.
  - **A name is a candidate** when its stripe's snapshot names it above the mark (`changed[name]`, which carries pending entries' generations too), when its stripe has no mark yet, when the changes since the mark were dropped (epoch moved, or `oldest_kept` past mark + 1), or when it is newly held since the last pass and the last snapshot of its stripe names it at any generation (or proves nothing). A name still pending with a live descriptor is looked up again only on a backoff (x2 a time from the interval, at most a day), so a delete that crashed between `P` and `D` costs a bounded number of look-ups.
  - **Marks advance only when resolved.** A stripe's mark moves to the generation read before its look-ups, and only once every candidate of that stripe was looked up and either let go or found live. A failed descriptor read, or a release refused because the shard is being answered, keeps the mark for the next pass.
  - **Look-ups per pass are capped** (64 indexes); the rest carry over with the mark held. Passes that found dropped changes are counted, since heavy descriptor churn (more than 256 changes a stripe an interval) turns the watch into a full look-up of that stripe's names.
  - **Look-ups read fresh descriptors** (a `DrainCommits` without its cache), and report a failed read per index, not as live (`gone_of` swallows errors today: a variant answers live, gone or failed).
  - **Release on a running node:** a new guard lets go of a shard unless it is being answered or was touched after the look-up began (a split half reserved after the read is kept).
  - Limits: a shard whose index name is unknown is never collected (counted); every node that writes descriptors must record changes in the stripes, as the index cache already requires.
  - Considered and left for later: a `meta_hint` from the deleting node to run the pass at once; reusing a writer's index-cache stripe snapshot.
- **G2: (a), batched removes, done as a diff.** The draft's guard was wrong: a confirmation pins and copies first and adds its line after (`copy_confirm.rs:214-249`), and an add of a line already in the cached chunk writes nothing. So a removal must be checked under the holdings chunk lock. Each pass removes the lines the record's cached chunks name that `held_shards()` lacks, through a new `Holdings` call that, chunk by chunk under the chunk lock, keeps any name a predicate says is held (pins present or being answered) and writes one chunk per lock hold. This needs no hook in each release path, so no path can be missed. `release_deleted` uses the same call (the drain's end does not need it: a draining holder refuses every confirmation; see As built). A `Fenced` answer ends the pass's removes.
- **G3: (a), out of scope.** In EBS-only mode an idle shard that never gets a newer request keeps its stale sets indefinitely; the bound is `MAX_AT_GENERATION` writers' sets and one claim set a generation of a held shard. A later step can read the register when G1 already looks a name up.
- **G4: (a), `serverless.copies.gc.interval`, dynamic, default `5m`, `0` off,** on by default with its cost measured as request-budget rows: an idle pass is k stripe GETs (k = stripes the held names hash to, at most 16); a node holding nothing, and interval `0`, make none. It is a fixed per-node poll like a lease renewal, not a per-index cost.

## As built

- **GC-i: the record, the release guard and the look-ups.** `Holdings::prune(held)` (crates/cluster/src/holdings/prune.rs) removes from every chunk the process has read the lines whose shard `held` says is not held, deciding and writing each chunk under the chunk lock a confirmation's add takes. `LocalCopies::holds` answers held for a shard with pins or a confirmation being answered. `release_unanswered` became `release_untouched_since(shard, looked)`, which keeps a shard being answered or answered at or after the look-up. `DrainCommits::gone_of` became `looks`, which also names the shards whose descriptor read failed and counts unnamed shards. The start's `release_deleted` uses all three. Its look-up instant is taken before the holder starts answering, not when the pass runs: a confirmation answered between the two (a restart's first confirmations, often of an index the descriptor read does not find yet) would otherwise count as older than the look-up and be let go. The drain's end still removes its released names with a plain apply: a draining holder refuses every confirmation, so no add can race it.

- **GC-ii: the pass, its setting and its stats.** `node_gc::Watch` (crates/node/src/node_gc.rs) holds the marks and the pending backoffs; `pass(now, step)` is what the tests call and `tick` runs it once the interval has passed. A ten-second renewal thread, started with the holder, ticks the watch once the reconcile thread installs it; that thread takes the marks before the start's `release_deleted` and installs the watch after it. The setting is `serverless.copies.gc.interval_millis` (dynamic, default 300000, `0` off, values under 10000 read as ten seconds), a millisecond count like the other copies settings rather than the `5m` the decision named. Node stats carry the pass's counters under `serverless_copies.gc`; `dropped` counts passes that found some stripe's changes dropped. Two rules the decision left open: a name resolved while its stripe's mark is held keeps that read's (epoch, generation) as its own mark and is looked up again only on a change since, so look-ups past the cap move on instead of repeating the first 64; and a pending delete with no backoff yet (pending already at the marks, its descriptor live at the start) is due at once. Backoffs and per-name marks are kept only for names held. The tests run the pass over fakes of the stripes, the descriptors, the local copies and the record; each was seen red under a planted fault: marks advanced with candidates unresolved, no backoff, no cap, dropped changes unseen, `changed` compared with `>=`, the release unguarded, the newly-held rule removed or widened, per-name marks ignored, a pending delete needing a backoff entry, backoffs kept for names no longer held, `dropped` counted a stripe or without a mark. The boot test fails when the reconcile thread never installs the watch.
- **GC-iii: the request budgets.** crates/node/tests/it/ebs_node_gc_budget.rs runs the pass over the real change stripes, descriptors and holdings record on the S3 emulator (the held copies a fake). Measured: an idle pass over two held indexes in two stripes makes 2 requests; with one of them deleted, 5: the two stripe GETs, one descriptor GET and one record swap for each of the two holdings chunks its shard lines hash to (the decision's "one swap a chunk touched"); a node holding nothing, and a day of ticks with the interval 0, make none. Provisional (emulator).

## Acceptance criteria

- AC-1: at the first pass after a held index is deleted, the holder lets go of its shards and removes their record lines; the pass is a function the tests call, not a timer.
- AC-2: a shard answered since start is let go on a running node; one being answered, or touched after the look-up began, is kept and its stripe's mark held, and the next pass lets it go.
- AC-3: a node that holds no shard makes no GC request; an idle pass reads only the stripes its held names hash to and looks nothing up.
- AC-4: an index deleted and created again under the same name is let go (another uuid); a settings update to a held index looks it up and keeps it.
- AC-5: a delete between the start's marks and its look-ups is let go at the first pass; a shard first confirmed after its index was deleted is let go at the next pass.
- AC-6: a stripe whose epoch moved, or whose changes since the mark were dropped, has every held name of that stripe looked up; look-ups past the cap carry over.
- AC-7: a pending delete whose descriptor stays live is looked up at most on the backoff (counted over many passes).
- AC-8: a failed stripe or descriptor read keeps every shard and the mark, and the next pass reads again.
- AC-9: a record line of a shard no longer held is removed at the next pass; a confirmation whose add runs between the pass's check and its write keeps the line (a seam runs it inside the chunk lock); `release_deleted` keeps a line the same way.
- AC-10: a shard with no index name is kept and counted.
- AC-11: interval `0` makes no request and releases nothing; the interval follows the register without a restart.
- AC-12: node stats count passes, stripe reads, look-ups, dropped-change passes, shards let go and lines removed (`serverless_copies.gc`, not a stock metric); the request budgets hold rows for an idle pass (k GETs), a delete pass (k + one descriptor GET + one swap a chunk touched), nothing held (0) and interval `0` (0).
