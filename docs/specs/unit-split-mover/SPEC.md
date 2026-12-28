# Unit split mover: splitting a live unit of an adaptive index

## Serves

[ADR 0110](../../adr/0110-adaptive-shards-split-online-from-the-published-commit.md) slice 3, second part, in the order its amendment fixes. Builds on [unit-split-build](../unit-split-build/SPEC.md) (the halves) and [split-fences](../split-fences/SPEC.md) (what every node keeps while a unit splits).

## Change

The node holding a unit as writer splits it while writes go on:

1. **Pin** (the Java's `NodeLogPins`). The node-log committer keeps the unit's records readable through its publishes, from what is unpublished at the pin onward, until the split ends, the pin time (30 min) passes, or the log writes its blob bound since the pin (beyond the Java). A lapsed pin makes the tail read fail rather than miss records, and only a pin's own holder lets go of it, so a holder whose pin lapsed cannot drop a later pin. Nothing is read or written for a pin; lapsed pins are let go with each lease renewal.
2. **Reserve** the halves' ids by descriptor compare-and-swap (`with_pending`), inside the build: once the unit's commit is restored and what each half keeps is decided, before either half is written. A split by size that would leave a half empty is declined there, before the reserve (unit-split-trigger).
3. **Build** the halves from a commit of the unit taken after the pin (`oss_writer::split::build`).
4. **Open the halves** as writers here: the open fence lets a pending split's halves open.
5. **Tail, phase one:** the unit's held records above that commit's checkpoint, read from this node's log and replayed into each half with the sequence identity they carry, routed by the new layout. Nothing is buffered whole. Both halves are then published to their registers.
6. **Hold** the unit's writes (the shard's quiet guard). Re-read the unit's head: it must still name this node at the term the unit was opened at, or another node took it before the reserve and holds writes this node never saw, and the split abandons. Read the rest of the tail, publish the halves again when it held any record, and check both halves are still held as they were.
7. **Switch:** the layout compare-and-swap, which requires the pending split to be this one, is the commit point. The halves are published before it, so a crash after it loses nothing the halves do not hold. A failure before it abandons the split: the halves are let go and the pending split dropped when it is still this one; the halves have acknowledged nothing. A switch whose answer is lost lets the unit go too, so its next write reads the layout again.
8. **Forward.** The held group and later writes for the unit are re-planned item by item onto the halves, for the writer's index-cache confirm window plus a margin (five minutes).
9. **Let go** of the unit: its slot, its head (given back), and its pin; the log trims what the halves' commits hold.

A dead node's log holding records of a unit the layout retired is collected without them: the switch landed only once the halves held them. A takeover of a half reads only the half's records, and a write routed by a layout older than the forward window opens the retired unit and is refused by the open fence (split-fences). Hibernation, hand-back and eviction leave the unit and its halves be while it splits. One split runs on a node at a time. `POST /_serverless/split/{index}/{unit}` asks the node to split a unit; it opens the unit first when no live node holds it, and is refused when one does.

## Acceptance criteria

- AC-1: a pinned shard's publish keeps the runs it covers readable (`held_runs`: what was unpublished at the pin and everything since), holding its epoch's trim point and deletion back, while other shards trim as before. Unpinning lets them go. A pin lapses once its time passes, or once the log writes more than its blob bound, and reading a lapsed shard fails until it is unpinned or pinned again.
- AC-2: the tail reader hands exactly the unit's records above the build's checkpoint, after a given position, to the half each one's routing (else id) names, in log order, and none of another shard; a second read from where the first ended hands only what landed since; a refused record stops the read with its reason; the reads cost the tail row of the budget.
- AC-3: `POST /_serverless/split/{index}/0` on an adaptive index taking writes throughout leaves every acknowledged document readable once, in the half its routing names; `_shards.total` is 2; unit 0 is retired in the layout.
- AC-4: a crash of the splitter before the switch leaves the layout with unit 0 live, and every acknowledged write readable after the takeover. The pending split is dropped by the next writer.
- AC-5: a crash of the splitter after the switch leaves every acknowledged write readable from the halves after a takeover.
- AC-6: collecting a dead node's log skips records of a unit the layout retired, and still judges a live unit, the unit of a pending split, and a pending half.
- AC-7: a split's S3 requests are within the budget below, counted by the emulator's meter.

## Test plan

- AC-1: `crates/writer/tests/it/node_log_pin.rs`, a committer on the emulator.
- AC-2: `crates/writer/tests/it/split_build/tail.rs`, a committer on the emulator and the meter's counts.
- AC-3 to AC-5: `crates/node/tests/unit_split/mover.rs`, real nodes over the emulated S3 front end; a crash is a node whose store traffic stalls (the frozen-node freezer) until the other node takes its units, then thaws.
- AC-6: `crates/janitor/tests/it/node_log/split.rs`, the collector over the emulator.
- AC-7: `crates/node/tests/unit_split/mover.rs`, the meter's counts against `split.unit.*` in docs/request-budgets.md.

## S3 request budget

| Operation | Requests |
|---|---|
| pin, unpin | 0 |
| reserve, switch | 1 descriptor GET + 1 conditional PUT each, retried on a lost race |
| build | s+3 GETs, 4 PUTs (unit-split-build) |
| tail | per log blob holding the unit's records: 1 header GET, and 1 slice (or body) GET when it holds records above the build's checkpoint |
| publish the halves | as any publish of a new shard |
| measured, a quiet split of 200 documents | `split.unit.gets`, `split.unit.puts`, `split.unit.lists` in [docs/request-budgets.md](../../request-budgets.md) |
| while the pin holds | 0 more requests. Log blobs holding the unit's records stay stored until the unpin, bounded by the pin's blob bound |

## Switch

`serverless.split.enabled`, a dynamic cluster setting, default false, read from the cluster register at each call (one GET). The endpoint refuses while it is off; the size trigger (the next slice) will run only while it is on. A node with it off does nothing new; the fences in split-fences always apply.

Decided by review, two to one. For a setting: a split holds the unit's writes and cannot be undone, ADR 0110 records a mixed-fleet race that stays open until the Java fences it, and only the operator knows the fleet has no Java writer; the flag costs one GET a call and gives one kill switch for every split. Against: a node nobody asks does nothing new, and authorization guards an operator call. The first two reviews disagreed; the tie-break chose the setting.

## Risks

- The hold has no deadline yet (ADR 0110 states 5 s): it lasts the second tail read, at most two half publishes, one head GET and the switch's compare-and-swap. A slow store stalls the unit's writes that long.
- A pin that lapses mid-split loses the tail: the split then fails at its tail read and abandons, with no data loss. Its cost is a rebuild on the next try.
- Forwarding past the margin relies on the open fence of split-fences: a write routed by a layout older than the window is refused, and its sender re-reads the descriptor.
