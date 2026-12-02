# Unit split trigger: splitting a unit when it grows past a size

## Serves

[ADR 0110](../../adr/0110-adaptive-shards-split-online-from-the-published-commit.md) slice 4. Builds on [unit-split-mover](../unit-split-mover/SPEC.md), which splits a unit when asked.

## Change

1. **Trigger.** After a refresh's publish or the publish timer's, the writer takes the index as its index cache holds it (no request; an index the cache does not hold is not offered), and for a live unit of an adaptive index with no split pending sums the file lengths of the manifest just written (in hand, no read) and compares the sum with `index.serverless.split.max_unit_bytes`. When the sum is at or over it, the unit is not moving, and no split runs or waits on this node, it starts one split of the unit on its own thread: a node-wide queue of one. Further offers while it runs are dropped; the next publish offers again. Publishes made to hand a shard back, hibernate or evict it, or by a split, offer nothing.
2. **Back-off.** A unit whose triggered split failed is not offered again on this node for a minute, doubling with each failure in a row up to a day; a split that is made forgets them. A try refused because another split runs is not a failure. So a split that cannot be made costs its build's requests a few times a day at most, not on every publish.
3. **Hold deadline.** A split holding the unit's writes gives way once the hold passes the deadline: it is checked after the head read and before the switch, and a split past it abandons as a failure before the switch does (halves let go, pending split dropped). After the switch, the split is committed. The deadline bounds how long a split may hold before it gives up, not the length of each step.
4. **Settings.** `serverless.split.enabled` (dynamic cluster setting, default false) gates the trigger as it gates the endpoint, read from the node's poll of the cluster register (no request of its own). `serverless.split.max_unit_bytes` (dynamic cluster setting, default 30 GiB, at least 1 KiB) is the cluster default of `index.serverless.split.max_unit_bytes` (index setting, taken at create and by a settings update); the index's value wins. `serverless.split.hold_millis` (dynamic cluster setting, default 5000, 1 to 60000) is the hold deadline. The hold deadline and the trigger read the values from the node's poll of the cluster register; the endpoint reads only the switch, from the register at each call.

## Acceptance criteria

- AC-1: with `serverless.split.enabled` on and a unit's published bytes over `index.serverless.split.max_unit_bytes`, a refresh of an adaptive index under writes leads to the unit splitting with no call to the endpoint; every acknowledged document is then readable once, in the half its routing names, and unit 0 is retired.
- AC-2: with `serverless.split.enabled` off, writes and refreshes past the size leave the layout as it was.
- AC-3: an index whose bytes stay under its own `index.serverless.split.max_unit_bytes` is not split while another index over its own is; an index setting overrides the cluster's.
- AC-4: a split whose hold passes its deadline (`serverless.split.hold_millis`) before the switch abandons: the endpoint answers 409 naming the deadline, the layout keeps the unit live with nothing pending, and every acknowledged write is readable.
- AC-5: `index.serverless.split.max_unit_bytes` is taken at create and by a settings update as a whole number of bytes from 1 KiB, and refused otherwise; the switch reads the cluster's values and keeps its defaults until it does.

## Test plan

- AC-1 to AC-3: `crates/node/tests/unit_split/trigger.rs`, a real node over the emulated S3 front end polling the cluster register every 100 ms; AC-3 asserts the kept index published past the cluster's size.
- AC-4: `crates/node/tests/unit_split/mover.rs`, a split with a 1 ms hold deadline under writes.
- Back-off, the switch's defaults and the manifest sum: unit tests in `crates/node/src/writer/split/trigger.rs`.
- AC-5: unit tests in `crates/node/src/create_settings.rs` and `crates/node/src/writer/split/trigger.rs`.

## S3 request budget

| Operation | Requests |
|---|---|
| the trigger's check, each refresh or timer publish | 0: the manifest is in hand, the switch, the cluster's size and the hold come from the node's poll of the cluster register, and the index from the writer's index cache as it holds it, unconfirmed |
| a triggered split | as the mover's budget (`split.unit.*`), less the endpoint's cluster register GET |

CPU: one cache lookup per refresh or timer publish while the switch is on, and one parse of the manifest just written when the unit is a live unit of an adaptive index; nothing while it is off. A split runs once per `max_unit_bytes` of growth of a unit, so requests scale with bytes.

## Switch

`serverless.split.enabled`, off by default (unit-split-mover's decision): the trigger runs only while it is on. The hold deadline is not a switch: it only bounds how long a split, which runs only while the switch is on, holds writes.

## Risks

- The writer's cached index can be older than its confirm window: an offer for an index whose split is pending elsewhere, or whose size changed, is refused or re-judged by the mover's descriptor read, at one GET. A settings change reaches the trigger when the cache next confirms the index.
- A unit whose bytes sit under one routing value cannot be split usefully: the half holding it is past the size again and splits again, each time leaving an empty half, until a unit covers one hash or the layout's slot limit refuses. The back-off spaces the refused tries; nothing stops the empty halves. A guard (no split of a unit whose last split left one half empty) is follow-up work.
- The default of 30 GiB is the ADR's, not measured here.
- A manifest with a file whose length is not recorded (an older Java writer's) is never summed, so such a unit does not split by size until it publishes from a Rust writer.
- A failed triggered split costs a full build (the unit's bytes read and its halves written) before it is abandoned; the back-off caps that at a few tries a day per unit.
