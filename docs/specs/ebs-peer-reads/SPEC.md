# Reads and copies from holders

## Serves

[ADR 0900](../../adr/0900-ebs-mode-with-pluggable-state-shard-copy-and-log-durability.md), slice 3, part 5 ("peer-first copies"), after [ebs-holdings](../ebs-holdings/SPEC.md), [ebs-copy-confirm](../ebs-copy-confirm/SPEC.md), [ebs-drain](../ebs-drain/SPEC.md) and [ebs-repair](../ebs-repair/SPEC.md). Huy (2026-12-07): avoid request failures when a search node has no shard data yet; in the S3-backed (hybrid) mode, warm copies are for latency and availability and must stay within the S3 cost budget. The pieces it wires are [peer-blob-copy](../peer-blob-copy/SPEC.md) (the `internal:serverless/copy/blob_read` action, `PeerBlobStore`, `BlobReadHandler`) and [extent-copy](../extent-copy/SPEC.md) (extents, `LocalFirst`).

## Today

- A Rust node runs every shard of a search it receives itself: there is no Rust-to-Rust per-shard search routing (the `internal:serverless/search/shard` action answers a Java coordinator's last-resort ask for a shard the node owns, with a limited query set). Which node gets a search is the client's or load balancer's choice.
- A search node reads a shard's files through `LocalFirst` over S3: a range inside an extent it holds on local disk is read from disk, anything else from S3. Each open queues the commit's extents for a background copy from S3 (`LocalCopies`, one worker, paced at `indices.recovery.max_bytes_per_sec`).
- Holders: the writer's gate asks `holders_to_ask_with(rule, writer copy, ranked, ...)`, with `ranked` = `readers_for(shard key, live search leases other than the writer, ...)`, zones first, then ranking (widened when the cut spans too few zones), with cooldown substitutes after refusals. A confirmed holder keeps every extent of the commit, pinned, on local disk.
- `BlobReadHandler` serves a range only inside an extent the node holds (its extents index is the allowlist); a part-held range answers NotFound. It is not registered on any node. `PeerBlobStore` is a read-only store over one peer, metered as peer calls, never S3.
- Nothing routes a reader to a holder: a reader that is not a holder reads S3 (hybrid). In EBS-only mode (not built) there is no S3 copy to fall back to.

## Costs that decide the design

- An S3 GET costs about $0.0004 per 1,000; same-region S3 transfer is free. Data between EC2 instances in the same AZ is free; across AZs it is $0.01/GB in each direction ($0.02/GB billed). One 8 MiB part across AZs is about $0.00016, about 400 times one S3 GET. So in hybrid mode a cross-zone peer read costs far more than the S3 read it replaces; a same-zone peer read saves the GET and cuts latency (sub-millisecond RTT versus S3's tens of milliseconds to first byte).
- No new state-store or S3 request may be added to find holders (METADATA COST GUARD); a reader must find a likely holder from what it already holds (leases, the index's settings, the shard's owner).

## Design questions (for review)

**Q1. Which peers a reader asks.**
- (a) The writer's own choice, recomputed: `holders_to_ask_with` over the reader's leases, the index's copy rule (from the descriptor the reader already caches) and the owner's node as the writer copy (or regional in hybrid). Matches the gate exactly when both see the same leases; diverges after substitutes and cooldowns.
- (b) The top `k` (say 3) of `readers_for(key, live search leases other than self and the owner)`, no rule: simpler, and usually contains the holder; misses a holder picked for zone spread far down the ranking.
- (c) A holder list written by the writer somewhere a reader reads anyway (commit register or manifest): exact, but changes formats shared with the Java shell, or adds a write; rejected unless (a) and (b) are judged too weak.

**Q2. Where peer reads happen.**
- (a) The background copier only: an open's extents are copied from a holder first, S3 after; foreground reads stay `LocalFirst` over S3 until the copy lands. Saves S3 GETs for copies; no foreground latency win for a cold reader.
- (b) Also read-through: a foreground miss is read from a holder before S3. Needs the store to know a key's shard (the `opened` call names the shard of each extent; packed blobs are shared by shards, so the lookup is key to the open shards naming it). Latency win for a cold reader; more peer load.

**Q3. Zones.** In hybrid mode peer reads go to holders in the reader's own zone only (else S3); in EBS-only mode, any zone (no S3 copy). Open: whether two nodes whose leases name no zone count as one zone.

**Q4. Serving.** Register `BlobReadHandler` on a transport lane of its own (`serverless.copies.peer_reads.workers`/`queue`, read at start, like the confirm lane), signed transport auth as every internal action; a full lane answers busy. Answers are at most 1 MiB, reserved from the transport pool.

**Q5. Misses.** NotFound, busy, timeout or an unknown action move to the next peer, then S3 (hybrid). A peer that answered NotFound for an extent is not asked again for that shard's extents for a while (a small bounded negative cache), so a reader whose guess is wrong pays one call per peer, not one per range.

**Q6. Switches.** `serverless.copies.peer_reads`: `off` (default until measured), `copies` (Q2 a), `read_through` (Q2 b); dynamic. Serving is on wherever the holder switch is on (a node only answers for extents it holds).

**Q7. Pace.** Peer copies share the copier's pace (`indices.recovery.max_bytes_per_sec`); the serving side is bounded by its lane. No separate peer rate unless the reviews want one.

## Out of scope

EBS-only mode's guarantees (no S3 fallback, a read refused rather than served from nowhere), routing whole shard searches to holders, disk weights and watermarks, peer reads for the writer's own opens.

## Decision

Two design reviews, then a tie-break on the unknown-zone rule (Q3); the rest agreed, with each review's guards kept.

- **Q1: one shared pure function, not a recomputation in the reader.** `ShardGate::ranked` and the holder pick move into `oss_cluster::copies` as one function the gate and the reader call. The reader's candidates are that function's answer with no exclusions (cooldowns and refusals are the writer's), then the next 2 of the ranking (substitutes are picked in ranking order, so they sit right behind), the reader itself dropped last (dropping it first would move the per-zone picks). After the zone filter at most 2 are asked. A writer-held list (c) is rejected (formats shared with the Java shell). Divergence (ramping, cooldowns, drain and repair asks with the regional copy) only costs a miss, which falls back to S3; counted per reason in stats.
- **Q2: the background copier only (a).** Its batches already name the shard; a peer list is worked out once a batch, and a `RelayCopier` over `PeerBlobStore` goes before the S3 one. `LocalFirst` and the foreground path stay as they are. Read-through waits for measured hit rates and a shard-tagged store a search open builds (a key-to-shard map in `Named` costs memory and a lock a miss), with `HedgedGets` (peer first, S3 hedge after a short delay).
- **Q3 (tie-break): both zones known and equal**, `zones::same` as the rest of the code treats a zoneless node (no zone matches nothing). A fleet that never set zones reads S3 as today; an operator turning peer reads on sets the zone attribute, even one value for the whole fleet. EBS-only mode, when built, ignores zones. A start warning names the switch on with no zone on this node's lease.
- **Q4: a lane of its own** (`serverless.copies.peer_reads.workers`/`.queue`, Scope::Node, read at start, as the confirm lane), signed transport auth; served wherever the node keeps local copies (any held extent, pinned or not; answering costs nothing unless asked). The peer client moves out from behind the `writer` feature so the reader-only build has it.
- **Q5: misses.** A short per-call deadline (250 ms plus a chunk's time at the pace) in place of the 10 s `BLOB_READ_TIMEOUT` for copies: one copier thread must not stall on a hung peer. A bounded negative cache keyed by (peer, shard, commit generation): NotFound skips that peer for that shard and generation for 60 s, busy for 2 s, a timeout, Unavailable or an unknown action for 5 min; bounded in entries like `FAILED_MAX`. Then S3.
- **Q6: `serverless.copies.peer_reads`** dynamic, `off` (default until measured) | `copies`; `read_through` added with its slice. Read by the copier each batch. Node stats: peer calls, bytes, extents copied from a peer, S3 GETs avoided, misses by reason (not found, busy, timeout, unavailable, other zone, no candidate).
- **Q7: the reader's own copy pace**, no separate peer rate; the serving lane and the busy cooldown bound a hot shard's load on its holders.
- **Found by the reviews, for later slices:** hybrid holders cover few zones (the writer's zone has none; with 3 zones and 2 copies a third of readers have no same-zone holder), so slice 2 weighs one holder per zone in hybrid mode (gate with the regional copy); peer bytes carry no checksum, so a corrupt holder disk spreads: slice 3 carries extent checksums (or footer checks of whole-file extents) before any default changes; an older commit's merged extent may be gone from a holder on a newer one (the negative cache's generation key); mixed fleets answer Unavailable (cached 5 min). Removed duplicate NotFound check in `PeerBlobStore` with slice 1.

## Build order

- Slice 1: copier copies from a same-zone peer first, S3 after, behind `serverless.copies.peer_reads` (off); the shared candidate function; the deadline and negative cache; stats.
- Slice 2: register the serving lane; measure holder load and hit rates (provisional, emulator); hybrid holder per zone if the numbers call for it.
- Slice 3: extent checksums checked on a peer copy.
- Slice 4: read-through behind `read_through`, with the S3 hedge, only if slice 1's numbers show it pays.

## Acceptance criteria

- AC-1: One pure `oss_cluster::copies` function gives the gate's ranking and holder pick and the reader's candidates; the gate calls it (its tests unchanged), and a property test over random leases, rules and writer copies shows the gate's asked set (no exclusions) is always within the reader's candidates, the reader never among them.
- AC-2: With `copies` on and a same-zone peer holding the extents, a cold open's copy makes 0 S3 GETs (emulator meter 0, peer meter above 0).
- AC-3: An extent a peer answers NotFound, busy, a timeout or an unknown action for is copied from S3: exactly one GET a missed extent; a peer is asked at most once per (shard, generation) within the NotFound cooldown.
- AC-4: No peer call when the zones differ or either lease names none.
- AC-5: A peer that never answers delays one extent by at most the deadline, and the copy goes on from S3.
- AC-6: With the switch `off`, no peer call and every request count unchanged (existing tests untouched).
- AC-7: Node stats show peer calls, bytes, extents from a peer, and misses by reason.
- AC-8: A node that keeps local copies serves peer reads on a transport lane of its own, `serverless.copies.peer_reads.workers` (2) workers and `serverless.copies.peer_reads.queue` (32), read from the register at start (a refused value takes the default; no environment variable sets them); a node without local copies registers nothing.
- AC-9: A Rust node's lease names its zone: the node attribute (stock's `node.attr.<attribute>`, here `OSS_NODE_ATTR_<ATTRIBUTE>`) for the first attribute the register's `cluster.routing.allocation.awareness.attributes` names, else `zone`; blank is none.
- AC-10: In a booted three-node fleet in one zone with the publish gate on, the two nodes that do not hold a shard copy its extents from the node that does, whether or not they cache the index.

## Deviations in the build (slice 1)

- Reviews of the build (two, both ship; fixes applied): a peer slower than its allowance (300 ms plus the extent at 16 MiB/s, not counting time spent writing and pacing here) is cut and left alone 60 s, since the 300 ms deadline is per call and a slow peer could answer each 64 KiB call in time; peer copies stream through a 1 MiB buffer (one call per MiB); busy and failing peers are remembered by peer for every shard, NotFound by (peer, shard); with the setting off nothing is counted and `peer_reads` is not shown; an extent already on disk or refused for room is no ask.
- The NotFound miss is keyed by (peer, shard), not (peer, shard, generation): a peer that missed a shard is not asked for it again within the cooldown even at a newer commit. Simpler, and never more calls than the AC allows; slice 2's hit rates say whether the generation is worth adding.
- At most two peers are asked for one extent; a peer missed lately is skipped without counting, so a later extent of the same batch may ask the next candidate.

## Slice 2 as built

- The serving lane: AC-8. A node starting registers `internal:serverless/copy/blob_read` behind a slot filled once its local copies exist; until then it answers busy. Reviews of the build (two, both ship after fixes; applied): the answer is held twice (message, then the frame the server copies it to), so a read reserves twice its length plus its buffer and sizes the message once; workers are capped at 8 (at most ~17 MiB of answers a node); the lane's bounds come from the settings; a refused value is named in a start warning; one rule picks the zone attribute (`zones::attribute`, both list forms).
- Found while building: Rust nodes never put a zone in their lease, so `zones::same` never held and no peer could be picked (and the gate's zone counts saw one zoneless zone). AC-9 adds it. `node.attr.*` is node-local, so it is the environment, as `opensearch.yml` is in stock; which attribute is the zone stays the register's. Since [node-settings-file](../node-settings-file/SPEC.md) AC-16 the attribute is read as stock reads it, from `opensearch.yml` or `-E`, with the variable kept as a deprecated fallback.
- A node that does not cache the index (it only searches) takes the cluster's copy count and no writer exclusion: the gate's holders are among the first ranked anyway, and the writer may hold the extents too.
- Holder load and hit rates, provisional (emulator store, one machine): in the booted three-node test both non-holders copied extents from the holder (the booted test counts peer extents, not store GETs; the unit tests pin a peer hit at 0 S3 GETs). A multi-zone measurement and the hybrid holder per zone wait for a fleet with zones (slice 2b, only if a third of readers lacking a same-zone holder shows in real traffic).

