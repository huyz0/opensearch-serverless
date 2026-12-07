# Drain-then-confirm decommission

## Serves

[ADR 0900](../../adr/0900-ebs-mode-with-pluggable-state-shard-copy-and-log-durability.md), slice 3, part 3 ("Scale-in drains first"). Parts 1 and 2 are [ebs-holdings](../ebs-holdings/SPEC.md) and [ebs-copy-confirm](../ebs-copy-confirm/SPEC.md).

A holder that leaves must not take a counted copy with it. Before an operator (or an autoscaler) stops a draining node, every shard it holds must have the rule's copies on other nodes, counted without it.

## Change

Design after two independent reviews (both "build with changes", agreeing on every point below; where they differed, on counting the writer, both readings are kept: hybrid counts S3, EBS-only needs the predicate below).

- **Who asks: the draining holder itself.** Once the node drains (`POST /_serverless/drain`, `Readiness::start_draining`; its lease loses the `search` role and its holder answers `Draining`), an evacuation loop on that node walks `LocalCopies::held_shards()`. Idle shards, shards with no live writer and shards whose register names no writer have no publish to hang off, and only the holder knows what it holds.
- **Barrier first.** Confirmations it gave just before the flag can still be counted by a writer's gate for up to that gate's deadline. So, before the first register read: wait for the confirm lane to empty, then until the last `Confirmed` answer is older than the largest copy deadline (60 s, the setting's cap). Also, `enough` stops counting a holder whose live lease lacks the `search` role, so a draining holder's confirmation counts for no new swap once writers see its lease.
- **Index names.** A held shard is `<uuid>/<n>`; the register and the ranking need the index name. The confirm request gains the index name (a new flag bit, `NAMED`; old writers' requests carry none) and the pin log records it in the shard's first frame. A held shard with no known name waits as `unknown_index`.
- **What it confirms.** For each held shard: read the descriptor (cached) and the commit register. Cases kept apart: a bucketed index waits as `bucket`; a descriptor absent, a tombstone, a uuid mismatch, or a shard number the descriptor lacks (a split's halves are republished gated) means gone, and the shard is released; a register absent while the descriptor names the shard means gone; restoring, read-blocked or a read error waits with that reason, never drops. Otherwise it asks over the key (manifest term, register's current generation): no holder keeps a set above that generation, so it is `Stale` only if the register moved, which re-reads the register. Whole lists first; later asks of the same holder in one drain are increments over the key it confirmed (`NeedWhole` falls back to the whole list). The drain's set shares the generation slot of the next commit at that term (a union: over-pins one generation) and counts toward `MAX_AT_GENERATION` (`TooManyTerms` maps to `NoRoom`: ask a substitute). It also covers every set the drainer itself keeps at a generation at or above the register's: pending commits that may still publish counting it.
- **How it counts.** Hybrid mode (S3 is the durable copy): S3 counts as the one writer copy whoever the writer is, the drainer included. EBS-only (an obligation on the slice that turns S3 off): the writer counts only if its lease is live, searching or ingesting and not draining, its head's term equals the manifest's, and it keeps its published files; otherwise the rule's `min_copies` must be holders. `copies::{enough, holders_to_ask}` take the writer as an `Option`, asking `min_copies` holders across `min_zones` zones when there is none. The drainer never counts.
- **When a shard is done.** Once enough, read the register again: if it moved, ask again over the new commit; only when stable, `release_held` (pins and the extents nothing else names). Holdings names stay ("may hold" is safe) and are reconciled in one pass when the walk is empty (at most 1,024 swaps, not one a shard). The loop re-walks `held_shards()` until it is empty, so a pin a late handler added is caught.
- **API.** With copy confirm on, `POST /_serverless/drain` answers `drained: false` until the evacuation is done (today it answers `drained: true` after the settle, which an autoscaler could trust too early). `GET /_serverless/drain` returns `state`, `held`, `confirmed`, `waiting` by reason (`fleet`, `bucket`, `unknown_index`, `restoring`, `error`), `drained` computed from live state (no pins held), `started_at`, `last_progress_at`. A repeated `POST` is idempotent. The lease carries `drain=evacuating|drained` so a controller sees a fleet's progress without calling each node.
- **Pace.** At most `OSS_EBS_DRAIN_SHARDS` (8, 1 to 64) shards at once, through the node-wide confirm slots.
- **Not persisted.** The drain is in memory, as today: a restart cancels it, and the node confirms copies again. The ADR's "drain by CAS on the membership record" is deferred; a controller re-issues the drain. Documented, not hidden.
- **Target pins** are ordinary generation pins, kept until a later generation supersedes them, not decommission pins released at the end (the ADR's wording; this is the safe reading). The confirm flags gain only `NAMED`.
- **Gate off or observe.** A newer commit counts the drainer only under `enforce`; the re-read loop runs whatever the mode.
- **Not in this part:** bucketed shards (they block `drained` as `waiting: bucket`; `OSS_EBS_COPY_CONFIRM` with `OSS_BUCKETS_ENABLED` is refused at start until they are built), the drainer's own writer shards in EBS-only mode (an obligation on the writer hand-over: it must gate first), cancel (undrain), dry-run, repair (part 4).

## Build order

- 3a: `copies` with an optional writer; `enough` ignoring holders without the `search` role; the `NAMED` flag and the index name in pin logs; refusing copy confirm with buckets.
- 3b: the evacuation loop (barrier, cases, re-read, release, re-walk, final reconcile) over seams, with tests over a scripted link and registers.
- 3c: the API, the lease attribute, boot wiring behind `OSS_EBS_COPY_CONFIRM`, a booted two-node drain test.

## Acceptance criteria

Written with each sub-part.

3a:

- AC-1: A holder whose live lease lacks the `search` role neither counts towards `enough` nor is among `holders_to_ask`; with no writer copy (`None`), the rule's `min_copies` and `min_zones` are met by holders alone.
- AC-2: `OSS_EBS_COPY_CONFIRM=true` with `OSS_BUCKETS_ENABLED=true` is refused at start, naming both settings; either alone starts as before.
- AC-3: A confirm request carries the shard's index name under the `NAMED` flag (at most 255 bytes; an unknown flag bit, `NAMED` without a name, or a longer name is refused written or read; a request without it round-trips as before). The holder records the name in the shard's pin log (frame tag `SHARD_NAMED`; logs written before it replay with no name), keeps the first name it learns, and `held_shards()` returns it after a restart and after a log rewrite.

3b (`oss_node::ebs_drain`, over seams; `copy_gate::ShardGate::keep` asks with any `WriterCopy`):

- AC-4: In the hybrid mode the object store's copy counts once, in a zone of its own (`WriterCopy::Regional`): under (2, 2) any one live searching holder is enough, a zoneless one too; under (3, 3) two holders in two distinct zones. With `WriterCopy::Absent` the holders alone make the rule. `LocalCopies::sets_from` lists the sets kept at a generation or above, in generation order.
- AC-5: No register is read until no confirmation is in flight on the node and its last `Confirmed` is at least 60 s old (polled at most every second); a drain stopped in the barrier reads and releases nothing. Just before each release the check is repeated: a confirmation after the barrier keeps the shard (`confirming`) until quiet again.
- AC-6: A shard is released only after holders confirmed its register's commit, at (manifest term, register's current generation), and a second read finds the register unmoved; a moved register or a `Stale` answer asks again over the new commit; a register that moves under each of 4 asks waits as `moving` with its pins kept (4 asks, 5 reads); a `Stale` answer over a register that did not move waits as `stale`.
- AC-7: The drainer is never asked; a holder's first request of a drain is a whole list naming index, uuid and shard, later ones an increment over the key that holder confirmed to the drain (a holder that lost it answers `NeedWhole` and gets the whole list); hybrid asks one holder under (2, 2), EBS-only asks two in two zones, widening the ranking past its cut when the cut spans too few zones for the holders alone (the drainer's own zone never counts); a fleet that refuses leaves the shard waiting as `fleet`, pins kept.
- AC-8: Every set the drainer keeps above the published generation is asked too, after the published one, in generation order; one of them short keeps the shard. A set kept at the published key itself (a writer's next commit over that generation) joins the published list in one whole request.
- AC-9: A gone shard is released without an ask; `bucket`, `restoring`, `error` and `unknown_index` wait with pins kept and are counted by reason in the status; walks that release nothing back off 1 s doubling to 30 s; once nothing is held the status shows nothing held or waiting, the holdings record is reconciled, again until it succeeds, and the drain ends `drained`. A stop wakes a drain sleeping between walks at once.

3c-i (the real seams, `oss_node::ebs_drain::{DrainCommits, HoldingsRecord}`, `copy_confirm::Activity`):

- AC-10: A confirm request counts in flight from before the holder reads whether the node drains until its answer is built, and a confirmation restarts the quiet before the request leaves the count; a request refused as draining confirms nothing. At the end of a drain the holdings record loses exactly the shards the drain let go (one write a chunk changed); a record another process took over is left alone and the drain still ends, as does one that is corrupt or full (a name left in it says only "may hold"). The holder and the drain share one `Activity` (`Holder::new` takes it); its in-flight count and the draining flag are paired by SeqCst fences.
- AC-11: A look reads the descriptor by the index name and the shard's commit register: two GETs, no LIST. The name standing for another uuid, no index, a shard neither a live unit nor a half of a split under way (a half is published, copies gated, before the layout makes it live), or no register means gone; a layout this node cannot read waits as `error`; a bucket member waits as `bucket`, an index carrying the restore mark as `restoring`, a register that does not parse or a file whose location or length cannot be followed as `error` (a manifest without lengths, as old Java writers wrote, waits so); else the commit at (manifest term, register generation) with the same extents a writer's gate sends for it. One 1 MiB buffer a look.

Obligations on 3c-ii (from the 3c-i reviews): keep the `Activity` boot gives the holder and give that same one to the drain; set the draining flag before the drain's first `quiet_for`.

Obligations on 3c (from the reviews): the confirm handler counts a request in flight before it reads the draining flag, and refuses every request once draining, before the drain starts (`Quiet`'s soundness); the drain gets its own `CopyGates` (its own counters; it shares the node's confirm-call slots only through the link); `regional` comes from the same setting that keeps S3 durable, never set apart from it. `LocalCopies::sets_from` builds lists under the node-wide pins lock: fine for a drain, not for a hot path.

Not in 3b: the real `Commits` (descriptor checked against the uuid, register, manifest), `Quiet` and `Record` seams, the API and the lease attribute (3c). The module needs both roles built (`reader` and `writer`), as the other modules that serve copies and ask holders do. A pause between a writer's gate and its swap longer than the barrier can still publish a commit counting this node after its shard was released; in the hybrid mode S3 keeps that commit, and repair (part 4) restores its copies; EBS-only must close it (the writer re-checks its holders' leases after the swap, or the barrier waits on the writers' lease views).

A held shard whose log was started without a name (a log written before this change) is rewritten with the name by the first change a named request makes; an idle shard held since before the upgrade keeps no name until then and waits as `unknown_index`. The name is taken on trust: the drain checks that the descriptor it finds by that name has the shard's uuid before acting (3b).

Rollout: holders are upgraded before writers (an older holder refuses the `NAMED` flag as malformed, so a newer writer's gated commits come back short until it is upgraded). The pin log format moves forward only: an older binary cannot read a `SHARD_NAMED` frame and discards that log, and with it the pins behind confirmations already counted, so a holder is not rolled back past this change while it holds confirmed copies.

## Cost

Per held shard, once a drain: a look before the asks and one after (and one per move), each a descriptor GET and a commit-register GET, so about four GETs a shard; one confirm call a request to each asked holder (transport only) and the holders' GETs of extents they lack (in hybrid mode, new cost when a target was not already a reader of the shard). Holdings: at most 1,024 chunk swaps at the end. No LIST. A drain of 100,000 shards: about 400,000 GETs, about $0.16 at S3 GET prices (a descriptor cache would halve it; not built). Time: at 8 shards at once and a round trip plus copy each, tens of minutes to hours for a large node (estimate, not measured).

## Risks

- A drain while the fleet cannot meet the rule never completes; that is the intended safety, reported as `waiting: fleet`.
- `drained` is a claim at a moment: a target lost afterwards leaves a shard short again, for repair (part 4).
- The drain's set duplicates the holders' set of the published commit, so targets reach their pin share sooner.
