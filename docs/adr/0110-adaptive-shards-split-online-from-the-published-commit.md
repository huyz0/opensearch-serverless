# 0110: adaptive shards split online from the published commit

**Status:** Accepted after two independent reviews, 2026-12-02

## Context

The Java shell has two shard modes beside core's legacy routing ([routing spec](../specs/routing/SPEC.md)): `index.serverless.shard_mode: fixed` (one unit per declared shard, routed by a 64-bit hash slice) and `adaptive` (one unit at create, split in two when it grows, ids never reused). The layout is the descriptor's `unit_layout` field; `oss-cluster::routing` already ports the hash, the layout, split planning, pending splits and apply, byte for byte. No Rust node uses it: create refuses `index.serverless.shard_mode` (501), and the writer, `GET`, update, by-query and routed search route every index by core's legacy function, so a document a Rust node writes into a Java-created fixed or adaptive index lands in a unit the Java never reads. The Java splits a unit online (`split/UnitSplitMover`): reserve the halves in the descriptor, pin the parent's log records, build both halves from the parent's published commit by a filtered `addIndexes`, hold the parent's writes, replay the log tail into each half's open, forward held writes to the halves, CAS the layout, wait one routing-cache window, publish and retire the parent. Nothing in the Java triggers a split yet.

Forces: requests scale with nodes and bytes, never with records or time per index; no lock or lease for correctness (CAS is the fence); one write log per node; bounded memory; a switch for any measured downside; the same blobs and descriptor as the Java, so a mixed fleet agrees on where every document is.

## Decision

Port both modes and the online split, in four slices, each its own spec and PR.

1. **Modes and routing** ([shard-modes](../specs/shard-modes/SPEC.md)). Create accepts `index.serverless.shard_mode` (`fixed` or `adaptive`, the Java's values and errors) and writes `UnitLayout::initial` into the descriptor; a moded index is never bucketed, as in the Java. Every path that turns an id into a shard (bulk, single-document write, `GET`/`mget`, update, by-query) and every path that fans out over an index's shards (search, count, msearch, refresh, health, rollover counts, delete pins, PIT and snapshot already do) uses one `IndexRouting` built from the descriptor: the layout's live units when there is one, `0..number_of_shards` and core's function when there is none. Slots (`next_unit_id`) bound shard ids; only live units are visited. Cost: zero requests, the layout comes with the descriptor read each path already makes.
2. **Split build** (`unit-split-build`). In the writer crate: restore the parent unit's latest published commit into the shard directory type the writer already restores into, build each half with lucene-rust's `IndexWriter::add_indexes_filtered` keeping the documents that are live in the parent (the filter is the whole live set, so a parent's delete must be kept out explicitly) and whose routing hash (the stored `_routing`, else `_id`) the half covers (a nested block follows its parent), refusing a bucketed unit, carry the commit's user data, and publish each half under its unit id at term 1 with no writer id, as the Java's `UnitSplitBuilder`. A copy, not a reindex: postings and doc values are merged, not rebuilt from source.
3. **Split mover** (`unit-split-mover`). In a new `crates/node/src/writer/split/` module, owning no file of the hand-back work: the Java's order. Reserve the split as pending (descriptor CAS), pin the parent's records in this node's log, build, hold the parent's writes (bounded, 5 s default), read the tail past the build's checkpoint, open each half on this node with the tail preloaded (each publishes before serving), forward the held and later writes for the parent to the halves, CAS the layout, wait the routing-cache window, publish and release the parent. A hold that expires before the halves open abandons the split (halves released, pending dropped, ids not reused); the parent never stopped serving. A pending split whose mover is gone (the parent's head moved to a later term) is dropped by the parent's next writer with a CAS of `without_pending`, so a dead splitter never blocks the index. Hand-back skips a unit with a pending split and the halves until the parent retires; the mover holds the parent's quiesce. The routing-cache wait equals the Java's. A split is started at first only by an internal admin call (`POST /_serverless/split/{index}/{unit}`), which is also the test hook. Crash tests kill the node at each step and check no acknowledged write is lost and no document is in two live units.
4. **Trigger** (`unit-split-trigger`). After a publish, the writer compares the manifest's segment bytes (already in hand) with `index.serverless.split.max_unit_bytes` (default 30 GiB, cluster default overridable per index) and, if over and no split of the index is pending, queues one split on a node-wide queue of one. `serverless.split.enabled` gates it: **off** by default, because a split holds the parent's writes for the halves' opens, a measured downside until the measurement says otherwise.

## Costs

Routing and the trigger's check: no request. One split, `s` the parent's segment blobs: about `s` GETs to restore, 2 publishes of one segment blob plus manifest and head each, 2 to 4 descriptor CASes, 2 head takes, 1 publish and release of the parent. Once per 30 GiB of growth per unit, so requests scale with bytes. CPU: one merge pass over the parent's bytes per split, off the write path, one split per node at a time; memory reserved as the writer's merge reserves (twice the merged size, refused rather than waited on).

## Consequences

- Rust and Java nodes put every document of a fixed or adaptive index in the same unit; an index with no mode is unchanged.
- An adaptive index starts as one unit whatever its declared count, so `_shards.total` counts units, as in the Java.
- A unit's replaced parent stays in the store until the janitor's term rule reclaims it, as for merged segments ([ADR 0059](0059-the-writer-merges-a-shards-small-segments.md)).
- Merging units back (shrink) is ported in the layout but not run.

## Reviews

Two independent reviewers were given the code and the options for each choice, not this decision. Both chose: routing before create and the split (a Java-created moded index is misrouted by Rust nodes today); halves by filtered copy; the Java's cut-over order; automatic splits off by default; fan-outs over live units through one descriptor-derived type. On the trigger one wanted the manual call first and the size trigger after, the other both in one step; both have the manual call no later than the trigger, which is the order above. Both added: drop a dead splitter's pending split, keep hand-back off a splitting unit, keep a parent's deletes out of the halves, a test that a pending or retired unit is never visited. A routed search of an adaptive unit spanning several declared shards returns the whole unit, as the Java does (no per-document hash filter); kept for parity.

## Alternatives rejected

- **Halves share the parent's segment blobs with per-half live documents.** No copy, but blobs referenced by two units: the janitor's term rule, packs and Java readers would all need new rules, the parent's bytes are never freed and every query on a half walks the parent's postings.
- **Reindex from `_source`.** Re-analyses every document (heavy CPU) and fails for fields not kept in `_source`.
- **Block the parent's writes for the whole build.** Minutes of refused or held writes on a large unit.
- **A periodic pass that reads manifests to find large units.** Requests per index on a timer, which an idle index must never make.
