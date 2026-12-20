# Repair walk: copying a lost holder's shards back up

Status: decided 2026-12-08 after two design reviews and a tie-break (W3, the retry read, and W5 (b)).

## Problem

docs/specs/ebs-repair built repair for hybrid mode only: after the grace, the rendezvous winner clears a lost holder's holdings record and copies nothing. A writer's gate restores an active shard's copies at its next publish, and an idle shard waits. That spec deferred three things to the EBS-only slice. Plan item 2 (/mnt/project-files/design/ebs-plan.md) adds a fourth:

1. Index names in holdings records (its Q3). The walk reads the descriptor and the register by index name, but a record names only `<uuid>/<n>`.
2. The active walk (its Q4). For each shard the lost holder recorded, have live holders keep the published commit until the rule holds without it, then clear the record.
3. A grace per index (its Q2). Stock's `index.unassigned.node_left.delayed_timeout`; a value shorter than the cluster's is clamped to it (agreed deviation).
4. Index deletes reaching holders. A deleted index's shards never publish again, so no writer releases their pins. Today they go only when a drain or a shed (docs/specs/ebs-disk-shed) lets them go. A holder that was down when the index was deleted, or that is up but never asked again, keeps them indefinitely.

`ebs` storage mode still answers 501 (docs/specs/ebs-opt-in), so the walk can only run in hybrid mode for now. There it is best effort and costs S3 GETs. The repair spec planned the switch `serverless.copies.repair` (`off`, `hybrid`), default `off` until reads go to holders (plan item 3), because a warm copy nobody reads is cost with no benefit. EBS-only, once accepted, repairs always.

What exists to build on:
- `ebs_drain::Evacuation::evacuate` is the per-shard step: look (descriptor + register), `ShardGate::keep` over the published key with whole lists, look again, done when unmoved. `DrainCommits::look` answers `Gone` for a deleted index, another uuid, a missing shard, or an absent register.
- `ebs_repair::end` waits the grace from the lease's expiry, reads the lease once, and clears. The winner is chosen per dead node id.
- `Holdings::reconcile(held)` rewrites each chunk to the whole held set at a holder's start.
- The confirm request already carries the index name (`FLAG_NAMED`), and the pin log keeps it (`held.index`).

## Questions and options

**W1. Names in records.**
- (a) A record line is `<uuid>/<n> <index>` once the holder knows the name. Lines without a name still parse. Matching, the chunk hash and removes use the key only. A duplicate key in one chunk is refused. `reconcile` and `apply` take `(shard, Option<index>)`. Holdings stay Rust-only and the branch has no deployed records, so the `v2` keys stay.
- (b) No change to records. The walk learns names from the pin logs of live holders. It cannot: they hold other shards.

**W2. The walk's shape.**
- (a) Factor the drain's step into a shared function, `copy_up(gate, commits, writer, shard, index, budget, excluded) -> Result<(), Waiting>`. The drain adds its own kept sets and the barrier; repair excludes the dead node id and has no kept sets. The repair coordinator, after the grace and the lease read, walks the dead record's names `node_concurrent_recoveries` wide (the drain's width), then calls `clear(dead, repaired)` where `repaired` is the shards that copied or were `Gone`. Shards still waiting stay in the record, and the entry retries with backoff.
- (b) A separate repair loop with its own look/keep code. More code, and the drain and repair would drift.

**W3. Hybrid cost control** (only when `serverless.copies.repair: hybrid`).
- (a) S3 counts as the writer's one copy (`WriterCopy::Regional`), so with the default rule only one holder is asked. Every recorded shard is copied: there is no cheap clock to skip idle shards (the register carries no time).
- (b) As (a), plus a per-death byte budget (`serverless.copies.repair.max_bytes`), past which the rest of the record is cleared without copying.
- (c) Copy only shards whose register generation moved since the holder's last confirmed key. The record would carry that key, which grows the record a lot.

**W4. Grace per index.**
- (a) The walk reads each shard's descriptor anyway (the look). A shard whose index sets a longer `index.unassigned.node_left.delayed_timeout` waits until expiry plus that, then is copied. A shorter value is clamped to the cluster value already waited.
- (b) The cluster value only (as today), deferring per index.

**W5. Deletes reaching holders.**
- (a) At a holder's start, after reconcile, look up each held shard once (one descriptor GET per held index, cached, plus one register GET per held shard) and release the `Gone` ones. Costs requests per held shard at each restart, never while running.
- (b) The node deleting an index tells each holder its gates remember for that index's shards: a `FLAG_RELEASE` at `u64::MAX`, at most once per holder, with one shared deadline. Holders down at that moment are covered by (a) at their restart. Costs requests per remembered holder at delete time only.
- (c) A periodic sweep on each holder, looking up every held shard. This is requests per held shard per period, which breaks "idle indices make zero requests".
- (d) Nothing: shedding past the high mark frees them eventually.

## Decision

- **W1: (a)** (both reviews). The key (`<uuid>/<n>`) refuses spaces. The index name is checked: 1 to 255 bytes, no spaces or control bytes. Chunk order, repeats and matching (`chunk_of`, `clear`'s repaired test, removes) use the key only, so `u/1 a` and `u/1 b` cannot both stand. A name that would make a chunk `Full` is written as the bare key instead. A name learnt after the key was recorded costs one more swap.
- **W2: (a), with a smaller shared step** (both reviews). The shared function is look, keep, look again, returning `Ok` or a `Waiting` reason. The drain keeps its own release, quiet check and kept sets. No exclusion list: `ranked()` already drops nodes without a live lease. Changes the reviews asked for:
  - The walk runs on its own thread, so a long walk never stalls the tick that finds and adds deaths.
  - `clear` gains a partial outcome: when chunks are kept, the entry stays and backs off. `Cleared` names the kept chunks, and a retry re-reads only those chunks (tie-break: a name added late by a paused process moves its chunk's generation, so that chunk is kept and read again). A node newly coordinating reads the whole record.
  - Before each batch, one lease read checks for revival and the rendezvous winner is re-checked. Copies made after a revival are wasted GETs, and `clear` still answers `live` at the end.
  - Repair's gates never send a let-go release.
  - The descriptor is cached per index for one walk.
  - Hybrid deadline: a shard still waiting `serverless.copies.repair.give_up_millis` (default 1 h) after the grace is cleared without a copy, because S3 holds its commit. An unnamed record line (written before names, or by a release) is cleared without a copy in hybrid. EBS-only, when accepted, waits instead.
- **W3: (a) only** (tie-break, with one review). S3 counts as the writer's one copy. There is no byte budget and no live-writer skip: a live writer does not mean an active shard, and with "skip idle" added it would copy nothing. Cost is paced by bytes, and the switch `serverless.copies.repair` (`off`, `hybrid`) defaults to `off`. Hybrid repair adds no durability, and the total cost of a zone loss is unbounded (record size times shard bytes). A budget comes back once reads go to holders and can be measured.
- **W4: (a)** (both reviews). Each index's `index.unassigned.node_left.delayed_timeout` is read once from the descriptor the walk looks up, and the wake-up time is kept in memory. A shorter value is clamped to the cluster value. A new coordinator reads it again once. Clearing a shard still within its grace loses nothing in hybrid.
- **W5: (a), with descriptors only; (b) dropped** (both reviews and the tie-break). At a holder's start, after its reconcile and off the startup path, one descriptor GET per held index (not per shard). It releases a shard only when the look answers `Gone`: index absent or tombstoned, another uuid, or the shard not in the layout, through `standing()` so a split half is not taken for missing. An error, a restore or a bucket keeps the shard. It skips shards being answered and removes released names from the record. The original (b) was wrong: a gate's remembered holders live on the writer, in memory, and there is no close-on-delete signal there. Gap: a holder that stays up keeps a deleted index's pins until it sheds or restarts. A fan-out needs a real delete signal first.

## Slices

- **a, names in records:** format, `Holdings` and `reconcile`, holders write names.
- **b, the walk:** the shared step, the repair walk thread, partial clear, per-index grace, the switch, the deadline, stats, and a booted test.
- **c, deletes at start:** the start-time check.

## Acceptance criteria

- AC-1: A record line with an index name round-trips. A line without one still reads. A key with a space, a bad name, and two lines with one key in a chunk are refused. Reconcile, apply, remove and clear match on the key only. A name that does not fit is written as the bare key.
- AC-2: A holder's record names the index of each shard it confirms, once known, including across a restart's reconcile.
- AC-3: The drain's existing tests pass unchanged on the shared step.
- AC-4: With `serverless.copies.repair: hybrid`, the coordinator of a dead holder copies each recorded, named shard until the rule holds without the dead node, then clears the record. Gone and unnamed shards are cleared without a copy. A shard still waiting keeps its chunk, the entry stays, and a retry reads only the kept chunks. Past the give-up deadline the shard is cleared anyway. With `off`, repair behaves as today.
- AC-5: The walk runs off the tick. A revival seen before a batch stops it. Repair sends no release.
- AC-6: A shard whose index sets a longer node-left timeout waits for it, read once. A shorter one is clamped.
- AC-7: At start, a holder releases the held shards of an index that is gone (absent, tombstoned, another uuid, shard not in the layout) and keeps the rest, with one descriptor GET per held index. It removes released names from its record.
- AC-8: Request counts are as stated: per death, the record read, one descriptor GET per index, a register GET per look, the copies' GETs paced by bytes, and clear, plus kept chunks per retry. Nothing while no holder is lost.
- AC-9: Booted: a holder is killed, a shard recorded only there is copied to another holder after the grace, and the record is cleared.

## Decisions while building

- Slice a, from two code reviews: within one batch, a line naming no index keeps a name given earlier in the batch, as well as one already recorded. When a chunk would pass the store's bound, every line in it is written as the shard name alone, recorded names included, so no line keeps a stale name. A reconcile counts only the writes it made.
- Mixed versions: an older binary reads a named line as one shard name. Its drain's remove of `u/0` then misses `u/0 logs`, which leaves the record naming more than the node holds (the safe direction). Its reconcile rewrites lines without names. Holdings are Rust-only, and the branch has no deployed records.
- Slice b: the walk lives in crates/node/src/ebs_repair/walk.rs (its seams `ShardCopy` and `WalkRecords`, so `ebs_repair` still builds without the writer) and walking.rs (the tick side). One walk runs at a time on a coordinator, and other entries wait their turn. A walk that kept chunks backs off like a failed clear (10 s doubling to 10 min), so a shard in a long index grace is copied at the first try after it. The walk is on only where the object store keeps every commit, because it counts that as the writer's copy. The repair's gates follow the cluster's copy settings at each tick, enforced, with each index's count from the descriptor a look read. A shorter index grace needs no clamp in code: a walk starts only after the cluster's grace.
- Settings: `serverless.copies.repair` (`off`, `hybrid`; default `off`, dynamic) and `serverless.copies.repair.give_up_millis` (default 3,600,000, 0 to 604,800,000, dynamic). Stats: `serverless_copies.repair.walk` once a walk ended.
- Slice b, from two code reviews (both found no clear of an unrepaired shard): a walk caches each index's descriptor until the next walk starts (`DrainCommits::caching`, at most 4,096 indices), so the grace read and both looks of every shard of an index cost one descriptor GET, where a drain still reads it at each look. The shards a walk repaired are remembered for the entry, so a retry of a kept chunk copies only the shards still waiting. The give-up time counts from the later of the cluster's grace and the index's own. The lease and the winner are checked once more before the clear. Not changed: the first walk reads the whole record and its clear reads it again (about 2,049 GETs a death, against 1,025 before), because clearing only the chunks found would miss one written between the read and the owner's delete; a shard in a long index grace is tried on the backoff (at most 10 min late), not woken at its time; a walk has no stop on shutdown (each ask is bounded by the budget); the walk stats' `in_grace` and `waiting` are the last walk's.
- Slice c: the check runs on the holder's reconcile thread once its record is reconciled, after the holder answers (`ebs_drain::DrainCommits::gone_of`, then `LocalCopies::release_unanswered`, which refuses a shard whose confirmation is being answered or was answered since start (since docs/specs/ebs-node-gc GC-i: `looks`, then `release_untouched_since`, answered since the look-up began, and the record pruned under its lock), under the same locks a confirmation takes; a writer asking for it means its index is live). It has no switch: it costs one descriptor GET an index held, once a start, and only lets go of copies no index can use. Names let go are removed from the record (three tries; a name left only says the node may hold it). A running holder still keeps a deleted index's pins until it sheds or restarts. Two code reviews found no wrong release and no race, and asked for tests of every case kept (added). The check runs before the drain is installed, so a drain asked during it answers `starting` for one descriptor read an index held; kept, so the two never let go of the same shard at once.
