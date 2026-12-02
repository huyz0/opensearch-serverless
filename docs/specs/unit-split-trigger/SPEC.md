# Unit split trigger: splitting a unit when it grows past a size

## Serves

[ADR 0110](../../adr/0110-adaptive-shards-split-online-from-the-published-commit.md) slice 4. Builds on [unit-split-mover](../unit-split-mover/SPEC.md), which splits a unit when asked.

## Change

1. **Trigger.** After a refresh's publish or the publish timer's, the writer takes the index as its index cache holds it (no request; an index the cache does not hold is not offered), and for a live unit of an adaptive index with no split pending sums the file lengths of the manifest just written (in hand, no read) and compares the sum with `index.serverless.split.max_unit_bytes`. When the sum is at or over it, the unit is not moving, and no split runs or waits on this node, it starts one split of the unit on its own thread: a node-wide queue of one. Further offers while it runs are dropped; the next publish offers again. Publishes made to hand a shard back, hibernate or evict it, or by a split, offer nothing.
2. **Back-off.** A unit whose triggered split failed is not offered again on this node for a minute, doubling with each failure in a row up to a day; a split that is made forgets them. A try refused because another split runs is not a failure. So a split that cannot be made costs its build's requests a few times a day at most, not on every publish.
3. **Hold deadline.** A split holding the unit's writes gives way once the hold passes the deadline: it is checked after the head read and before the switch, and a split past it abandons as a failure before the switch does (halves let go, pending split dropped). After the switch, the split is committed. The deadline bounds how long a split may hold before it gives up, not the length of each step.
4. **One-sided splits.** A split by size whose build would leave a half with no document is declined once the build has restored the unit's published commit and decided what each half keeps, before the split is reserved or either half is written, and that unit is not offered again for the longest wait, a day. The judgement is of the published commit, not of records still in the node log. Its documents sit under routing values that one half covers, so the full half would pass the size again at once and every further split would add an empty unit. A split asked for through the endpoint is made as asked.
5. **Settings.** `serverless.split.enabled` (dynamic cluster setting, default false) gates the trigger as it gates the endpoint, read from the node's poll of the cluster register (no request of its own). `serverless.split.max_unit_bytes` (dynamic cluster setting, default 30 GiB, at least 1 KiB) is the cluster default of `index.serverless.split.max_unit_bytes` (index setting, taken at create and by a settings update); the index's value wins. `serverless.split.hold_millis` (dynamic cluster setting, default 5000, 1 to 60000) is the hold deadline. The hold deadline and the trigger read the values from the node's poll of the cluster register; the endpoint reads only the switch, from the register at each call.

## Acceptance criteria

- AC-1: with `serverless.split.enabled` on and a unit's published bytes over `index.serverless.split.max_unit_bytes`, a refresh of an adaptive index under writes leads to the unit splitting with no call to the endpoint; every acknowledged document is then readable once, in the half its routing names, and unit 0 is retired.
- AC-2: with `serverless.split.enabled` off, writes and refreshes past the size leave the layout as it was.
- AC-3: an index whose bytes stay under its own `index.serverless.split.max_unit_bytes` is not split while another index over its own is; an index setting overrides the cluster's.
- AC-4: a split whose hold passes its deadline (`serverless.split.hold_millis`) before the switch abandons: the endpoint answers 409 naming the deadline, the layout keeps the unit live with nothing pending, and every acknowledged write is readable.
- AC-6: a unit whose documents all share one routing value is not split by size: the try reads the unit and is declined before its reserve (the layout's next unit id stays 1, one live unit, nothing pending), and later publishes start no other try (they read no more than writes with no split tried, within one request).
- AC-7: a split by size that fails is not tried again on later publishes within its back-off: the layout's next unit id stays where the one try left it.
- AC-5: `index.serverless.split.max_unit_bytes` is taken at create and by a settings update as a whole number of bytes from 1 KiB, and refused otherwise; the switch reads the cluster's values and keeps its defaults until it does.

## Test plan

- AC-1 to AC-3: `crates/node/tests/unit_split/trigger.rs`, a real node over the emulated S3 front end polling the cluster register every 100 ms; AC-3 asserts the kept index published past the cluster's size.
- AC-4: `crates/node/tests/unit_split/mover.rs`, a split with a 1 ms hold deadline under writes.
- AC-6: `crates/node/tests/unit_split/trigger.rs`, the reads of ten rounds of writes and refreshes with splits off, then on (the try's restore), then ten more (no second try); and the build's own test that a declined split writes nothing, in `crates/writer/tests/it/split_build/limits.rs`.
- AC-7: the same file, writes and refreshes after the first try. A failed try reserves two unit ids, so a second try would move the next unit id; no reserve means no second build either, which is where a failed split spends its requests.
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

## Default

Measured to stay off. `writes_through_a_split_against_writes_with_none` in `crates/node/tests/unit_split/evidence.rs`: one node on the emulator at the Java's request latency (provisional), two writers sending bulks of 10 for 20 s over a unit of about 2,000 documents, three runs each.

| | bulk p50 | bulk p99 | bulk max | GETs | PUTs |
|---|---|---|---|---|---|
| no split | 152.5 to 153.8 ms | 174.6 to 186.0 ms | 176 to 190 ms | 60 | 179 to 180 |
| a split at 10 s | 152.8 to 154.7 ms | 191.0 to 360.2 ms | 1,747 to 1,752 ms | 229 to 236 | 243 to 250 |

The downside is the hold: a split holds the unit's writes for about 1.7 s at that latency (the max column), which reaches the window's p99 in two runs of three; a longer window would dilute the p99, so the number to weigh is the stall, bounded by `serverless.split.hold_millis`. Each split also makes requests no write without it makes: the restore, two half publishes and three descriptor CASes (about 170 GETs and 65 PUTs here, growing with the unit's segments). The build rule turns a feature on by default only with no extra S3 requests, which a split cannot meet, so splits stay off by default. Two further reasons keep them off: a split cannot be undone, and ADR 0110's mixed-fleet race stays open until the Java writers fence a split. A split happens once per `max_unit_bytes` of a unit's growth, so the cost spread over a day is small; turning it on is the operator's call per cluster.

## Risks

- The writer's cached index can be older than its confirm window: an offer for an index whose split is pending elsewhere, or whose size changed, is refused or re-judged by the mover's descriptor read, at one GET. A settings change reaches the trigger when the cache next confirms the index.
- A unit whose bytes sit under one routing value cannot be split usefully. The guard declines such a split before its reserve and before either half is written, so a try costs the restore (the unit's bytes read, GETs only), once a day per unit and node; no unit id is taken. A unit where one half would be nearly empty but not quite is split; its full half can pass the size again soon.
- The default of 30 GiB is the ADR's, not measured here.
- A manifest with a file whose length is not recorded (an older Java writer's) is never summed, so such a unit does not split by size until it publishes from a Rust writer.
- A failed triggered split costs a full build (the unit's bytes read and its halves written) before it is abandoned; the back-off caps that at a few tries a day per unit.
