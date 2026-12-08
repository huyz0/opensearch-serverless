# EBS mode's copy settings as persisted settings

## Serves

[ADR 0900](../../adr/0900-ebs-mode-with-pluggable-state-shard-copy-and-log-durability.md), slice 3. Huy (2026-12-07):
- operational knobs are OpenSearch-style persisted settings, not environment variables; the environment keeps only bootstrap and node-local values;
- the minimum copy count is an index-level setting;
- copy behaviour (concurrency, throughput) is tunable, reusing stock settings where they fit.

Parts 1 to 3 ([ebs-holdings](../ebs-holdings/SPEC.md), [ebs-copy-confirm](../ebs-copy-confirm/SPEC.md), [ebs-drain](../ebs-drain/SPEC.md)) read every knob from `OSS_EBS_*` and `OSS_LOCAL_COPY_*` environment variables.

## Stock settings that fit

Read from OpenSearch `main` (`RecoverySettings`, `ThrottlingAllocationDecider`, `AwarenessAllocationDecider`, `UnassignedInfo`, `IndexMetadata`):

| Stock key | Stock meaning, default, scope | Our knob today |
|---|---|---|
| `index.number_of_replicas` | copies beyond the primary; default 1; index, dynamic | `OSS_EBS_MIN_COPIES` (2 = writer + 1); accepted today and dropped (reads back 0) |
| `index.auto_expand_replicas` | `<min>-<max>` replicas by node count; index, dynamic | none (accepted and stored) |
| `cluster.routing.allocation.awareness.attributes` (+ `force.<attr>.values`) | spread copies across zone values; cluster, dynamic | `OSS_EBS_MIN_ZONES`; zones already read from the attribute ([zones](../zones/SPEC.md)) |
| `indices.recovery.max_bytes_per_sec` | node's recovery traffic, in and out; 40mb; node scope, dynamic | `OSS_LOCAL_COPY_BYTES_PER_SECOND` (128 MiB/s) for the holder's copy pace |
| `indices.recovery.max_concurrent_file_chunks` | parallel chunks per file; 2 (1 to 5); dynamic | none: a holder copies one file at a time |
| `indices.recovery.max_concurrent_remote_store_streams` | parallel remote-store downloads; cores/2; dynamic | none |
| `cluster.routing.allocation.node_concurrent_incoming_recoveries` | recoveries into a node at once; 2; dynamic | `OSS_EBS_COPY_CONFIRM_WORKERS` (4) and `_QUEUE` (64) |
| `cluster.routing.allocation.node_concurrent_outgoing_recoveries` | recoveries out of a node at once; 2; dynamic | the drain's 8 shards at once |
| `index.unassigned.node_left.delayed_timeout` (+ the cluster default `cluster.routing.allocation.unassigned.node_left.delayed_timeout`) | wait before re-allocating a departed node's copies; 1m; dynamic | none: repair's grace period (part 4) |
| `index.write.wait_for_active_shards` | copies a write waits for; 1 | none (not used here: our gate is at publish) |

## Options for review

- **O1, the minimum copy count.**
  - (a) `index.number_of_replicas`, with copies = replicas + 1 (the writer's copy is the primary). With copies on, the count is stored and read back instead of dropped. With copies off it stays dropped, as today. Stock clients send 1, which gives our default of 2. `auto_expand_replicas` is stored but not acted on.
  - (b) A new `index.serverless.copies.min`, with the cluster default `serverless.copies.min`. `number_of_replicas` keeps reading back 0.
- **O2, the minimum zone count.**
  - (a) Derived: with an awareness attribute set, copies must span `min(copies, zones in the fleet with a live search holder)` zones; without one, a single zone.
  - (b) Explicit: `index.serverless.copies.min_zones` with a cluster default (2).
  - (c) Both: (a) as the default, (b) to override.
- **O3, throughput and concurrency.** Reuse the stock keys, each a dynamic cluster setting the node reads through the settings poll:
  - `indices.recovery.max_bytes_per_sec` paces the holder's copies, node-wide, inbound. Its default stays our measured 128 MiB/s rather than stock's 40mb. The difference is documented.
  - `indices.recovery.max_concurrent_file_chunks` sets parallel ranged GETs per copy (default 2, 1 to 5).
  - `node_concurrent_incoming_recoveries` sets copy-confirm lane workers. The lane is built at start, so a change applies at the next start. Default 4, ours, not stock's 2.
  - `node_concurrent_outgoing_recoveries` sets a drain's or a repair's shards at once (default 8).
  - Anything stock has no key for gets a `serverless.copies.*` key.
- **O4, the switches.**
  - Copy confirm on or off, and the publish gate mode: one static cluster setting, `serverless.copies.mode` (`off`, `observe` or `enforce`), read at start like the other moved knobs. The old variables are ignored, with a warning.
  - `OSS_LOCAL_COPY_DIR`, `_BYTES` and `_MAX_EXTENTS` stay in the environment: they describe this node's disk.
- **O5, the confirm deadline.** `serverless.copies.confirm_timeout`, a dynamic time value (default 10s, at most 60s; the drain's barrier waits out the maximum). Stock's `indices.recovery.internal_action_timeout` (15m) is a different thing.
- **O6, the repair grace period (part 4).** Use `index.unassigned.node_left.delayed_timeout` and its cluster default, as stock does. It is already accepted and stored.

## Decisions

Two design reviews, then a tie-break on O1, the zone override and O4.

- **O1: a new key, not `number_of_replicas`.** The key is `index.serverless.copies.min` (dynamic, index scope). Its cluster default is `serverless.copies.min` (2). The operator's cap is `serverless.copies.max` (dynamic, cluster, default 8, at most 8); a larger value is refused at `PUT`, 400.
  - `number_of_replicas` stays as [replicas-accepted](../replicas-accepted/SPEC.md) leaves it: accepted, dropped, reads back 0.
  - Reasons (the tie-break and review A): Logstash, Beats and templates send 1 by habit. Stock's "replicas 0 while loading" advice would silently lower durability. `auto_expand_replicas` `0-all` means nothing as a floor. The read-back would depend on the mode. In the S3-backed mode a habitual 1 would turn on warm copies (disk and GETs) for most tenants.
  - A copy here is a node's disk copy. The writer's copy counts; in the hybrid mode the object store also counts as one, in a zone of its own, as today (`NodeConfig::object_store_keeps_commits`).
- **O2: zones from stock's forced awareness, no per-index knob.**
  - When `cluster.routing.allocation.awareness.force.<attr>.values` is set, copies span `min(copies, the forced values)` zones. A lost zone does not lower the count; that is stock's own guard against losing an AZ.
  - When it is unset, the cluster setting `serverless.copies.min_zones` (2) is used, capped at the copies.
  - Deriving zones from live holders alone was refused: losing an AZ in a 2-AZ fleet would silently lower durability.
- **O3: reuse stock keys whose meaning matches; give the rest a `serverless.copies.*` key.**
  - `indices.replication.max_bytes_per_sec` paces a holder's confirm copies. Its default, `-1`, falls back to `indices.recovery.max_bytes_per_sec`, which paces drain and repair copies. Both are dynamic. Ours defaults to 128mb, the measured local copy rate, not stock's 40mb; `include_defaults` and the compatibility page say so.
  - `cluster.routing.allocation.node_concurrent_outgoing_recoveries` sets a drain's or a repair's shards at once. It is read every walk, default 8 here, not stock's 2.
  - `indices.recovery.remote_store.parallel_download.max_concurrent_parts` sets parallel ranged GETs a copy, once a holder copies in parallel; until then it is not read.
  - `max_concurrent_file_chunks` (a source pushing chunks) does not fit, and is not used.
  - `node_concurrent_incoming_recoveries` is not reused for the confirm lane: stock counts recovering shards and changes it live, while ours counts request workers fixed at start. The lane takes `serverless.copies.confirm.workers` (4) and `serverless.copies.confirm.queue` (64), both static, read at start.
- **O4: two switches.**
  - The holder is on when `OSS_LOCAL_COPY_DIR` is set, the node's own disk fact, and buckets are off. `OSS_EBS_COPY_CONFIRM` is gone, and named in a warning when set.
  - The publish gate is `serverless.copies.publish_gate` (`off`, `observe` or `enforce`), a dynamic cluster setting read at every publish. An operator can step back to `observe` in an incident without restarting writers, and a rolling restart has no mixed modes.
  - `OSS_EBS_PUBLISH_AFTER_COPIES=enforce` with a register that does not say `enforce` refuses to start, so an upgrade never silently lowers durability. Any other old value is ignored with a warning, as for the other moved knobs.
- **O5:** `serverless.copies.confirm_timeout_millis`, dynamic, 10,000 ms, from 100 to 60,000. It is in milliseconds, not a stock time value ("10s"), because this repo's settings registry has no time kind yet; the other millisecond knobs are named the same way. The 60s maximum is fixed, since the drain's barrier waits it out. A commit's round takes the value once.
- **O6:** repair's grace period is `index.unassigned.node_left.delayed_timeout`, with stock's cluster default, `cluster.routing.allocation.unassigned.node_left.delayed_timeout` (1m), in part 4. Repair must not read every index's descriptor when a node leaves: the confirm request carries the index's count, and the holder keeps it with its pins. Built (ebs-repair 4c): the cluster key, read by the repair; the index key arrives with EBS-only mode's walk.

Not taken here:
- `cluster.routing.allocation.exclude._name` as the stock drain trigger (a node finding itself excluded starts its drain, at no request cost) goes in a later change, with the zone-level decommission API.
- Reporting `index.replication.type: SEGMENT`.
- `wait_for_active_shards` is left as it is.

## How a per-index count reaches the gates

- A publish round reads the shard's rule (copies from the index's settings, capped by the cluster cap; zones as in O2) once, at its start. A raise applies to the next commit.
- An open writer must see a settings update with no new request. The path the update takes to the publisher is named, and bounded, in the AC that builds it.
- A drain asks with the larger of the rule when it started and the rule now, so lowering the count never lets a node leave short.
- More copies than live search holders: under `enforce`, publishes wait as today (`CopiesShort`). Health turns yellow, with the shard counted as unmet, so the stall is visible.

## Build order

- S-a: the cluster settings above, followed live where dynamic: the gate mode and timeout, the paces, the drain's shards; the lane's workers and queue at start. The holder is on with the local copy directory. Old variables refused or warned.
- S-b: `index.serverless.copies.min`, the cap and the zones, reaching the writer's gate and the drain per index.
- S-c: unmet copies in health and stats.

## Design of S-c: unmet copies in health and stats

A shard is **short** on a writer when its last gated round under `enforce` ended `CopiesShort` (or its readiness check found the fleet cannot meet the rule) and no round since ended `Enough`. Its commits stay staged; writes are still taken by shards already open. Today nothing outside the writer's log lines says so.

Options:
- **C1, node-local only.** `GET /_nodes/stats` gains a `serverless_copies` section per node: the gate counters (`GateStats`) and the short shards now (count, and up to 32 `index[shard]` names). Health is unchanged (green/red only). No request, no format change.
- **C2, C1 plus a lease field.** The writer adds a bounded `short` field to its lease (the count, and up to 8 index uuids), written at its next renewal (no extra request; the lease is renewed anyway). Cluster health reads leases it already reads: any writer with short shards makes the status `yellow` and adds them to `unassigned_shards` (stock's meaning for "a copy the cluster wants is missing"); scoped health counts only the named uuids (a writer past 8 uuids marks every index yellow). Needs the Java shell's lease decoder to ignore the new field (to be checked; the dead-lease digest decoder too).
- **C3, a per-index register.** The writer writes the short state to a register per index; health reads it. A PUT per change: refused by the S3 cost rule.

Decision (two design reviews, agreed, no tie-break): **C1 and C2 together, C2 changed.**
- A real `NodeLease` field, `copies_short: {"shards": n, "uuids": [..at most 8]}`, written only while n > 0 and the gate is `enforce`: a lease with none is byte-identical to today's. Rust models it, so a Rust digest keeps it (a Java digest writer drops it: health may then read green, never a false yellow; documented).
- The field never pushes a lease past `MAX_LEASE_BYTES` (2,048): uuids are dropped first, keeping the count; the node log comes first. A refresh reads an oversized lease as not live (a liveness check as alive), so this bound is a liveness rule, tested with 20 epochs and 8 longest uuids.
- Written at the next renewal, never by a PUT of its own (counted).
- Unscoped health: `yellow` when any live, unrevoked lease names n > 0, `unassigned_shards` = the sum, `yellow_reachable` true; red wins over yellow; a wait for green waits while short, a wait for yellow is met. Scoped health: yellow for an index whose uuid a writer's lease names, or, when the writer named none or more than it could, for an index with a shard whose head names that writer as owner (never every index).
- Only `enforce` counts; under `observe` the stats show the counters (`observed_short`) and no short shards. An expired lease counts nothing (dead holds never count): health follows the head and owner rules until the next writer reports.
- Staleness up to about one renewal plus one refresh plus the digest's age (about 60 s).
- No switch: yellow appears only under `enforce`, off by default.
- Open before building the lease part: Java's own lease size cap and whether its revoke path re-encodes leases, against the shell at commit 3920dc36 (the checkout here has no shell); the fixtures show Java's parser ignores unknown fields (`fixtures/node-leases/cases.txt` case 8).

Build order: S-c-i, the short set in the gates and `_nodes/stats` `serverless_copies` (C1); S-c-ii, the lease field, its bound and the digest; S-c-iii, health.

## Cost

No new S3 request: cluster settings ride the existing poll (one GET a node per interval), index settings ride the descriptor reads already made.

## Acceptance criteria

S-a-i (the `OSS_EBS_*` knobs as cluster settings, `oss_node::copies_setting`):

- AC-1: `serverless.copies.holder.enabled` (false), `serverless.copies.confirm.workers` (4, 1 to 64) and `serverless.copies.confirm.queue` (64, 1 to 4,096) are read from the cluster register at start. `serverless.copies.publish_gate` (`off`), `serverless.copies.min` (2, 1 to 8), `serverless.copies.min_zones` (2, 1 to 8) and `serverless.copies.confirm_timeout_millis` (10,000, 100 to 60,000) are read there at start too. The variables they replaced (`OSS_EBS_COPY_CONFIRM`, `_WORKERS`, `_QUEUE`, `OSS_EBS_PUBLISH_AFTER_COPIES`, `OSS_EBS_MIN_COPIES`, `_MIN_ZONES`, `OSS_EBS_COPY_DEADLINE_MILLIS`) are ignored and named in a warning. More zones than copies is capped at the copies, never refused.
- AC-2: `OSS_EBS_PUBLISH_AFTER_COPIES=enforce` with a register that does not say `enforce` refuses the start, naming the setting; any other value is only warned of.
- AC-3: A writer started with the gate on follows the register while it runs. The mode (`off` included), the copies, the zones and the timeout are read again at each register read, and taken by the next commit's round. A value its setting refuses keeps the one in force, and a removed key takes the default. Booted: a lone writer under `enforce` refuses a write for want of holders, then takes it once `serverless.copies.min` is set to 1 through `PUT /_cluster/settings`, with no restart. A writer started with the gate `off` has no gates until it restarts (documented in the setting).

- AC-4: The holder switch on in the register never stops a node from starting. A node keeping no local copies, a node serving buckets, and a node with no reader (no local copies kept) confirm nothing: the action answers `Off`, and the start warns why.
- AC-5: A writer started with the gate `off` that reads it on in the register says, at each newer register read, that it must restart to gate. Gates installed after the first register read still take the register's values: they are applied at every read, not only at a newer register (no request).

S-a-ii (the stock copy keys, `oss_node::copy_tuning`):

- AC-6: `indices.recovery.max_bytes_per_sec` paces the copies a reader makes of the shards it opens, and `indices.replication.max_bytes_per_sec` the copies a holder makes for writers and drains; replication `-1` (the default) takes the recovery rate; a recovery rate of 0 or `-1` paces nothing, as stock's; an unset or unreadable recovery rate is 128mb. Sizes read as stock reads them (`40mb`, `1.5gb`, `512kb`). Both are applied at every register read, no request; a new rate paces from the moment it is set, and a copy sleeping under the old rate stops sleeping within 100 ms (a tiny rate such as `1b` is never stuck in force). `OSS_LOCAL_COPY_BYTES_PER_SECOND` is ignored and named in a warning. Booted: both nodes take 40mb and 0 within 10 s of a `PUT /_cluster/settings`.
- AC-7: `cluster.routing.allocation.node_concurrent_outgoing_recoveries` sets the shards a drain asks about at once, read at each walk; unset, it takes `cluster.routing.allocation.node_concurrent_recoveries`, as stock's does; default 8, 0 asks about one, at most 64.
- AC-8: A value stock refuses for any of the four keys (an int key takes 0 to 2^31-1, no spaces) refuses the update (400) and writes nothing, a good key beside it included; a value it takes is stored with no "not read" warning.

Deviations from O3, found while building (the sizes parse as stock's except that a size past 2^63 bytes is refused where stock saturates, and `-1b` is refused):

Deviation from O3: the recovery rate paces a reader's own copies, not drain and repair copies. A drain's or repair's copies are made by the holder asked, so they take the replication rate, as a writer's confirmations do; the reader's own copies are the ones stock's recovery rate is nearest to (a node pulling a shard it serves). `indices.recovery.max_concurrent_file_chunks` and the parallel-parts key stay unread until a copy runs ranged GETs in parallel.

S-b (an index's own count, `copy_gate::rule`):

- AC-9: `index.serverless.copies.min` (1 to 8, dynamic) is taken at create and at `PUT /<index>/_settings`, a value out of bounds refused (400). A writer's round takes the index's count, read from the index cache its writes keep (no request), else `serverless.copies.min`, cut at `serverless.copies.max` (8, 1 to 8, dynamic). The zones are the distinct values of `cluster.routing.allocation.awareness.force.<attr>.values` for the zone attribute when it names any, else `serverless.copies.min_zones`, never more than the copies. The cap and the zones follow the register at every read. Booted, under `enforce` with no holder: an index of count 1 publishes and one of the cluster's 2 does not; an update to 1 reaches the open writer and its next write publishes; `serverless.copies.max` 1 lets a third index publish with no restart.
- AC-10: A drain takes each index's count from the descriptor its look reads anyway (no other request), and the register's settings at each walk, always enforcing. For each shard it never asks fewer copies, or zones, than the rule in force at the node's start (uncut by a later cap or zones), nor fewer than any earlier walk asked of that shard: lowering a count, the index's or the cluster's, the cap or the zones, never lets a node leave a shard it has asked about short. A shard's gate in a writer keeps the last index count it learnt: a cache miss never lowers it to the cluster's.

S-c-i (the short shards in node stats, `copy_gate::short`):

- AC-11: A writer's gates keep the shards short now: from a round under `enforce` that ended short until a round ends with enough or stale, the writer lets the shard go, or the gate leaves `enforce` (a deleted index's shards go when the writer forgets them), and a shard whose readiness check found the fleet cannot meet its rule for 120 s after the check. `observe` counts nothing short. At most 4,096 shards are kept; past that, expired checks are dropped first, then `short_shards_capped` is true and the count is a floor. `GET /_nodes/stats` (metric `serverless_copies`) answers, on a node with gates, the mode, every gate counter, the count of short shards and up to 32 `index[shard]` names; no request. Booted: a lone writer under `enforce` that refuses a write names `logs[0]`, and names none once the count is lowered to 1 and the write publishes.

S-c-ii (the short shards in the writer's lease, `oss_format::CopiesShort`):

- AC-12: A lease carries `copies_short: {"shards": n, "uuids": [..]}` last, only when n > 0: a lease with none (or 0) is byte-identical to before, and a 0 read is none. `uuids` names at most 8 index uuids and is left out when the writer's short shards span more indices than that or its short set is full. The field never pushes a lease past 2,048 bytes: a write that does not fit drops the uuids, then the field, and a lease too long without it is refused as before; a lease with twenty epochs, the longest ids and every field keeps the count. Read leniently, since the field only informs health and the lease's node log must stay readable: a field of another shape (not an object, no `shards` count, a repeat inside it, uuids that are not strings) reads as none, unknown fields are skipped and uuids past 8 dropped; bytes that are not JSON, or the field repeated in the lease, still refuse the lease as any field does. A Rust digest keeps the field. A writer whose lease leaves the field out to fit says so once in its log (health then reads green) and again after it next fits. The writer sets it from its gates before each renewal, under `enforce` only, with no request of its own. Booted: a lone writer under `enforce` that refuses a write renews a lease naming 1 shard and the index's uuid, and a lease with none once the write publishes.

S-c-iii (cluster health, `health_route::short`):

- AC-13: Health reads the leases the membership holds (no request). Unscoped: `yellow` while any live, unrevoked lease names shards short, `unassigned_shards` their sum (and in `_cat/health`'s `unassign`), `yellow_reachable` true while yellow; red wins. Scoped: an index is yellow when a short writer names its uuid (its shards whose head names that writer as owner, at least 1) or names no index and owns some of its shards by head (those shards only, never every index); never more than a writer's count or the index's shards; the index's `unassigned_shards` and the scoped total add them; a red index stays red. A wait for green waits while yellow and times out 408; a wait for yellow is met by yellow or green. Per-shard states are unchanged (the lease does not say which shard). Booted: the lone writer that refuses a write turns `GET /_cluster/health` and `/_cluster/health/logs` yellow with 1 unassigned, a wait for green times out, `_cat/health` reads `yellow 1`, and both read green once the write publishes.

Deviations from the plan, found while building S-c-iii (and its two reviews):
- A short shard stays active (it is served) and counts in `unassigned_shards` as its missing copy; the scoped percent counts it in the whole, as stock's does for a missing replica.
- The cap of a writer's count is per index: indices asked together can add up to more than it, and a writer that names no index (more than 8, or a full set) makes every index it owns shards of yellow, up to its count, short or not. A named writer never reaches another index.
- `yellow_reachable` reads true while the status is yellow, not "yellow can occur"; `_cat/indices` `health` and `_shard_stores` stay as before (green, nothing listed): they read no lease.

Deviations from the plan, found while building S-c-ii:
- Staleness is one renewal period: a third of the lifetime the lease was stamped for, which the heartbeat anchor makes longer than the lease time (about 100 s at the defaults with the anchor), not the 60 s the design said. Asking for a renewal when a shard turns short would put the field within a few seconds, at one PUT for each change; the design ruled out a PUT of its own, so health may lag by that period.
- The Java shell, at the recorded commit, skips the field as unknown (`fixtures/node-leases/cases.txt` case 8) and, as its `toBytes` writes only the fields it models, presumably re-encodes without it in a digest it writes and in a revoke; that is inferred, not checked against the shell's source (a revoked lease counts nothing, so only a Java digest could hide it: green, never a false yellow). No Java change is needed for the field to be safe; the shell's own lease size cap is still unchecked here (its source is not in this checkout), so a Rust lease is kept within the 2,048 bytes the Rust reads. Before a fleet mixes Java and Rust nodes under `enforce`, check that cap: a Java cap under a Rust writer's lease length would read the writer as not live.
- For health (S-c-iii): Rust's revoke and release re-encode a lease with the field, so health must skip revoked and expired leases; a wait for green after lowering a count can stay yellow for one renewal period; shards short from a readiness check may have no head naming the writer, so the owner fallback for an unnamed set can miss them.

Deviations from the plan, found while building S-b (and the two reviews of it):
- The drain's floor is the rule when the node started (its gates are made then), not when the drain was asked; per shard, the most a walk asked is kept for the rest of the drain.
- A writer reads an index's count from the index cache its writes keep. A shard's gate keeps the last count it learnt, so an eviction, a full stripe or a search's entry replacing the writer's does not lower it. Until the gate first learns a count (a shard whose first publish comes before any write looked the index up on this node, after a takeover or replay), it takes the cluster's count. A node with the index cache off (`OSS_INDEX_CONFIRM_MS` 0) never learns one and gates every index at the cluster's count; it warns at start when the gate is on.

Deviations from O4, found while building:
- A writer turns the gate on only at its next start (O4 said "read at every publish"). Every writer would otherwise carry per-shard gates, and pass-wide parallel flushes, from the start; the mode, rule and timeout of a gate that exists follow the register, `off` included, which keeps the incident path (enforce to observe or off with no restart).
- The holder switch: the holder stays a switch (a cluster setting read at start), not "on whenever `OSS_LOCAL_COPY_DIR` is set". A holder reconciles its holdings record at every start, one GET for each of the 1,024 chunks. Turning it on for every node that keeps local copies would add that cost to nodes that never hold for anyone, against the S3 cost rule; the reviews had not weighed it. A node that cannot hold (AC-4) ignores the switch, warned, rather than refusing to start. Tests and embedders that build a `NodeConfig` with `from_lookup` read the old variables directly and skip the register; the next register read then puts the register's gate settings (often defaults) in force. Only `persisted::node_config`, which `main` uses, reads the register at start. The drain's gates take the rule and timeout at start until S-b makes them per index.
