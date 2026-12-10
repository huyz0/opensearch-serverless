# EBS open items: the drain's gaps and holder copy stats

## Serves

Item 10 of the EBS plan (/mnt/project-files/design/ebs-plan.md): open items the drain and holder slices left ([ebs-drain](../ebs-drain/SPEC.md)): the writer's pause between its gate and its swap, a drain attribute in the lease, stopping the drain thread when the node drops, and copy stats for holders.

## What exists

- A draining holder refuses every confirmation once draining (in-flight counted before the flag is read) and waits for a barrier before its first register read: no confirmation in flight and the last `Confirmed` at least 75 s old (`ebs_drain.rs`, `BARRIER` = the 60 s ask cap plus 15 s swap room). Per shard it has other holders keep the commit the register names, with any set it keeps at that key unioned in, then every other set it keeps at or above that generation, in generation order (`to_keep`, ebs-drain AC-8), and releases the shard only if the register did not move and the barrier still holds.
- ebs-drain's "Not in 3b" paragraph says a writer pausing between its gate and its swap longer than the barrier "can still publish a commit counting this node after its shard was released", and that EBS-only must close it.
- The lease is parsed leniently on both sides: Rust skips unknown fields (`oss_format::node_lease`, `read`), and the Java shell's `NodeLease` parser `skipChildren()` on any field it does not name (checked on `feature/serverlessshell`). Writer reports already ride the lease at renewal with no extra PUT (`writer/lease.rs` `CopiesReport::stamp`, field `copies_short`). A draining node already drops the `search` role from its lease (`lifecycle` stamp), and gates neither ask (`holders_to_ask_with`) nor count (`enough_with`) a holder without it; the phase (evacuating or drained) is visible only through `GET /_serverless/drain` on each node.
- `Evacuation::start` spawns thread `ebs-drain` and forgets its handle; `Evacuation::stop` sets a flag and wakes it; nothing calls `stop` (`Node::drop` in `boot/node_impl.rs` does not), so a node dropped in a test or a process that closes its node keeps a drain thread asking holders until the process ends.
- A holder's copies (`local_copy/answer.rs`, `held.rs` `copy_pinned`) fetch from the object store only, one run (up to 16 MiB) a GET, serially, with the publish class's or the bulk class's copier. They add to the same `Stats.copied`/`bytes`/`refused`/`failed`/`corrupt` counters as the reader's copy worker. Those `Stats` are not in node stats at all (`Node::copy_stats` serves tests). `serverless_copies` shows gate stats, repair, gc, scrub, `peer_reads` (the reader worker's peer copies), `read_through` and `shed`. Nothing counts confirmations answered by outcome or a holder's GETs; `Activity` counts expired requests but nothing shows them.

## Options reviewed

**O1. The pause between gate and swap.**
- (a) Already closed by AC-8; prove it and correct the text. A commit a writer gated with this node's confirmation has its set pinned here before the answer left (pins are applied before copying, ebs-drain 2b-ii). The barrier passes only after every such answer is at least 60 s old and no new one can start, so at the first register read every commit that counted this node and is not yet published is a set kept above the published generation, and `to_keep` has other holders keep it before the release. A swap that lands after the release then names a set that other holders keep under the copy rule (the drainer's zone never counts). Work: a unit test that walks exactly this sequence (confirm `g+1` here, writer paused, drain releases, register then moves to `g+1`: the targets were asked `g+1` before the release), and the "Not in 3b" sentence rewritten. Any set released here before the drain (a later request over a higher generation releasing older sets) is released the same way on a holder that is not draining, so it is not the drain's gap.
- (b) The writer bounds confirmation age: `GateVerdict::Enough` carries when its oldest counted confirmation was answered, and `swap_commit` re-asks (same key, `Over(key)`, no copy where files are held) when that is older than half the barrier (30 s). Narrows, does not close: the register request itself can be delayed after the check.
- (c) The writer re-reads its counted holders' leases after an applied swap and re-asks the published commit of others when one is draining or gone. One lease read per publish (or a cached view), and a commit published short until the re-ask.

**O2. A drain attribute in the lease.**
- (a) `drain: "evacuating" | "drained"` written by the draining node's renewal (`stamp` like `copies_short`; no extra PUT; visible within one renewal, 20 s by default). Informational: a controller reads every node's progress from the leases it already reads.
- (b) (a), and gates skip holders whose lease says `drain` when ranking whom to ask (`holders_to_ask_with`), so a writer stops spending a round and a 5 s cooldown on the refusal it would get. A stale view still asks and gets refused, as today.
- (c) (a) or (b) with an immediate lease write when the phase changes: one PUT a drain transition.

**O3. Stop the drain thread when the node drops.**
- (a) `Node::drop` calls `stop()` on the installed evacuation, and does not join: the thread ends at its next step (an ask already sent waits for its answer, at most the copy deadline).
- (b) (a), and `start` keeps the `JoinHandle`, which `drop` joins after `stop`, bounded by the copy deadline (10 s default, at most 60 s).

**O4. Copy stats for holders.**
- (a) A `serverless_copies.holder` object, shown once a confirmation was answered: answered by outcome (`confirmed`, `refused` by refusal name), by class (`publish`, `bulk`), runs fetched (GETs) and bytes, by source (`s3` now; `peer` reserved for when holders copy from peers, always 0 until then), plus the existing local `Stats` counters a holder shares with the reader worker (`copied`, `bytes`, `refused`, `failed`, `corrupt`, `evicted`, `delete_failed`, `pin_syncs`, `torn_pins`) under `serverless_copies.local`. Atomics on the answer path, no request.
- (b) (a) with per-index counts. Rejected up front: unbounded keys on a node holding thousands of shards.

## Decision

Two independent reviews read the code; both chose (a) for every item, with the corrections folded into "What exists" above (barrier 75 s, sets at or above, the `search` role already dropped, `shed`, `expired`).

- **O1 (a), and one hole closed.** What closes the pause is not the barrier's age: pins are applied and fsynced before a holder copies or answers, a draining node refuses every confirmation and counts in-flight ones before reading the flag (draining never turns off), and a writer swaps only over the register generation it read, so every set a writer can still publish counting this node is kept here at or above the generation a look finds, and `to_keep` has other holders keep it before the release; `release_below`/`drop_below` drop sets only once the register is past them, when the paused swap fails anyway. After a restart `Activity` starts with no last confirmation and the barrier passes at once; that is safe only because pins are replayed from the pin log. Review B found the hole: a shard's first commit is gated over the absent register (generation 0), and a look that finds the register absent answers `Gone`, so the drain released the shard without `to_keep` or the barrier. Fixed: a descriptor naming the shard with no register is a commit at generation 0 with no files; the published entry is not asked when its list is empty, sets kept at or above 0 are asked, and the shard settles as any other. (b) narrows without closing; (c) costs a lease read a publish. Pins given up at replay when the bounds shrank, and pins shed (hybrid only), are holder-wide restart and shedding gaps, not the drain's.
- **O2 (a).** A `drain` field (`evacuating` or `drained`) written by the renewal only while the node drains, so other leases keep their bytes, within `MAX_LEASE_BYTES`. (b) exists already through the `search` role; (c) adds a PUT.
- **O3 (a), plus a stopped stage.** `Node::drop` stops the installed drain through the `Evacuate` seam and does not join (an ask in flight waits up to the 60 s cap, per shard thread). The node's drain wiring gets a stopped stage, so an `install` that comes after the drop (the holdings reconcile thread) never starts the thread.
- **O4 (a), trimmed.** `serverless_copies.holder`: confirmations by outcome (confirmed, each refusal, expired), by class (publish, bulk), runs fetched and bytes; no `peer` field until holders copy from peers. `serverless_copies.local`: every local `Stats` counter. New code in new modules (`local_copy.rs` is at 500 lines, `health_route.rs` at 498).

## Acceptance criteria

- AC-1: a drain that finds the register absent while it keeps a set at generation 0 has other holders keep that set before it releases the shard: a test fails on the old `Gone` answer. A test of the paused writer's set at the register's own generation, under the same term and under another, fails when the union at the key is dropped or "at or above" becomes "above"; one variant runs with `quiet_for` at its restart value.
- AC-2: a draining node's lease carries `drain` within one renewal of the phase change; a node not draining writes the same lease bytes as before; a lease without the field reads as not draining; a test keeps `holders_to_ask_with` skipping a lease without the `search` role. The Java parser is not changed.
- AC-3: after `Node::drop` returns, the drain starts no new shard ask, and an evacuation installed after the drop never starts its thread (a test on the condvar sleep, not an injected one).
- AC-4: `GET _nodes/stats` on a holder that answered confirmations shows `holder` and `local`, and a test checks them against the confirmations (each outcome, expired included), runs and bytes it sent. No module goes past 500 lines.
- AC-5: no request added: existing request budgets unchanged, and the absent-register look reads what it read before.
- AC-6: ebs-drain's "Not in 3b" sentence on the pause is rewritten to say what closes it.

## As built

- OI-i: the absent-register look (`ebs_drain/wiring.rs`) and `keep_up`'s skip of its empty list, with no second look when nothing was asked (the code review's catch: one look, as before).
- OI-ii: `Evacuate::stop` (default nothing); `NodeDrain` gains a `Stopped` stage that `install`, `not_owner` and `start` respect; the node's `ebs-gc` renewal stops the drain when it is dropped with the node (`Renewal::spawn_closing`), so no field is added to `Node` (moved to `boot/copy_confirm/gc_tick.rs`; a panicking GC pass is caught so the thread whose close stops the drain lives on; the stop can wait behind one GC pass in progress, joined before the drop returns). `Evacuation::start` spawns nothing once stopped, so a stop racing a drain request leaves no thread.
