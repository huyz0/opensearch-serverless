# Unit split mover: splitting a live unit of an adaptive index

## Serves

[ADR 0110](../../adr/0110-adaptive-shards-split-online-from-the-published-commit.md) slice 3, second part, in the order its amendment fixes. Builds on [unit-split-build](../unit-split-build/SPEC.md) (the halves) and [split-fences](../split-fences/SPEC.md) (what every node keeps while a unit splits).

## Change

The node holding a unit as writer splits it while writes go on:

1. **Pin** (the Java's `NodeLogPins`). The node-log committer keeps the unit's records readable through its publishes, from what is unpublished at the pin onward, until the split ends, the pin time (30 min) passes, or the log writes its blob bound since the pin (beyond the Java). A lapsed pin makes the tail read fail rather than miss records, and only a pin's own holder lets go of it, so a holder whose pin lapsed cannot drop a later pin. Nothing is read or written for a pin; lapsed pins are let go with each lease renewal.
2. **Reserve** the halves' ids by descriptor compare-and-swap (`with_pending`).
3. **Build** the halves from a commit of the unit taken after the pin (`oss_writer::split::build`).
4. **Tail, phase one:** the unit's held records above that commit's checkpoint, read from this node's log and streamed into each half, routed by the new layout. Nothing is buffered whole.
5. **Hold** the unit's writes (the shard's quiet guard). Read the rest of the tail.
6. **Open the halves** as writers here.
7. **Switch:** the layout compare-and-swap, which requires the pending split to be this one, is the commit point. A failure before it abandons the split; the halves have acknowledged nothing.
8. **Forward.** The held group and later writes for the unit are re-planned item by item onto the halves, for the writer's change-stripe window plus a margin.
9. **Publish** the halves, release the unit's head, and unpin.

A takeover of a log skips records of units the layout does not hold live. Hand-back and hibernation skip a unit being split. `POST /_serverless/split/{index}/{unit}` asks the node holding the unit to split it.

## Acceptance criteria

- AC-1: a pinned shard's publish keeps the runs it covers readable (`held_runs`: what was unpublished at the pin and everything since), holding its epoch's trim point and deletion back, while other shards trim as before. Unpinning lets them go. A pin lapses once its time passes, or once the log writes more than its blob bound, and reading a lapsed shard fails until it is unpinned or pinned again.
- AC-2: the tail reader hands exactly the unit's records above the build's checkpoint, after a given position, to the half each one's routing (else id) names, in log order, and none of another shard; a second read from where the first ended hands only what landed since; a refused record stops the read with its reason; the reads cost the tail row of the budget.
- AC-3: `POST /_serverless/split/{index}/0` on an adaptive index taking writes throughout leaves every acknowledged document readable once, in the half its routing names; `_shards.total` is 2; unit 0 is retired in the layout.
- AC-4: a crash of the splitter before the switch leaves the layout with unit 0 live, and every acknowledged write readable after the takeover. The pending split is dropped by the next writer.
- AC-5: a crash of the splitter after the switch leaves every acknowledged write readable from the halves after a takeover.
- AC-6: a takeover of a log holding records of a retired unit skips them.
- AC-7: a split's S3 requests are within the budget below, counted by the emulator's meter.

## Test plan

- AC-1: `crates/writer/tests/it/node_log_pin.rs`, a committer on the emulator.
- AC-2: `crates/writer/tests/it/split_build/tail.rs`, a committer on the emulator and the meter's counts.
- AC-3 to AC-6: `crates/node/tests/`, real nodes over the emulated S3 front end, with the existing crash rig.
- AC-7: the same test, with the meter's counts.

## S3 request budget

| Operation | Requests |
|---|---|
| pin, unpin | 0 |
| reserve, switch | 1 descriptor GET + 1 conditional PUT each, retried on a lost race |
| build | s+3 GETs, 4 PUTs (unit-split-build) |
| tail | per log blob holding the unit's records: 1 header GET, and 1 slice (or body) GET when it holds records above the build's checkpoint |
| publish the halves | as any publish of a new shard |
| while the pin holds | 0 more requests. Log blobs holding the unit's records stay stored until the unpin, bounded by the pin's blob bound |

## Switch

`serverless.split.enabled`, a dynamic cluster setting, default false. The endpoint refuses while it is off. A node with it off does nothing new; the fences in split-fences always apply.

## Risks

- A pin that lapses mid-split loses the tail: the split then fails at its tail read and abandons, with no data loss. Its cost is a rebuild on the next try.
- Forwarding past the margin relies on the open fence of split-fences: a write routed by a layout older than the window is refused, and its sender re-reads the descriptor.
