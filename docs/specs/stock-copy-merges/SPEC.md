# Stock copies merge their small segments

## Serves

Milestone M4 of [ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md), item 6: a Rust data node indexes at least as fast as a Java one ([stock-m4-bench](../stock-m4-bench/SPEC.md)). One shard on a Rust node indexed 800,000 documents at about 38k docs/s on main against Java's 107k to 145k on the same sandbox. Stack samples put most of each bulk's apply in the id lookup over the committed segments (`Shard::committed_current`, `lookup::locate`), which looks up every new id in every segment of the last commit, as Java's `VersionsAndSeqNoResolver` does. A stock copy never merged (the local engine deferred merges, [stock-local-engine](../stock-local-engine/SPEC.md)), so every refresh and every flush added a segment for good: about 70 segments by the end of the load, and more for every hour a copy indexes. Java's `TieredMergePolicy` keeps a shard near ten.

The other half of the lookup cost was in lucene-rust: a segment's terms enum answered `seekExact` through a full `seekCeil` (lucene-rust PR 1097, which this change pins).

## Change

- `oss-stock-engine` `Schema`: `merging`, the merge settings source and gate a shard merges by after a refresh (`Shard::with_merging_from`, the hybrid writer's merge, ADR 0059); `None` never merges, as before. A reopened copy keeps it (`LocalShard::schema`).
- Node `stock_shards` `merging.rs`: `StockMerging`, built from the node's `serverless.writer.merge.*` settings (`MemberConfig::stock_merge`), `None` when `serverless.writer.merge.enabled` is false. Each copy merges under the node's settings with its index's `index.merge.policy.segments_per_tier`, `max_merge_at_once` and `max_merged_segment` in their place, held to the node's bounds and cap (`writer::merging::resolved`, as a hybrid writer's shard). The index's policy is read from the applied state at every refresh, matched by index UUID, so a policy update reaches open copies.
- One gate serves every stock copy of the member, one merge at a time. Once the member serves a storage mode, it is the writer role's gate (`WriterRole::merging_shared`, handed over in `open_bucket`), whose reservations come from the node's memory budget, with the writer role's node settings. Before that, or on a member holding only stock copies, it is a gate of its own reserving twice the merge cap from a pool that holds just that; on a member holding stock copies the cap is held to an eighth of the member's memory (`MemberConfig::read`), so that pool is at most a quarter of it. A merge never waits for memory: a copy refused tries at its next refresh.
- Node `stock_shards`: `StockShards::merging` and `Recoveries::merging` pass it to every schema they open a copy with (`schema_in`), so primaries, recovered replicas, promoted and relocated copies all merge.
- lucene-rust pinned to its main at 3fe3b7d9, which merged PR 1097 (`seekExact` on a segment's terms enum) beside PRs 1093, 1094 and 1096.

A merge runs inside the refresh, under the copy's lock, as the hybrid writer's does; Java merges on its own threads. Bulks wait for it. Every refresh path merges: the scheduled refresh, a search's refresh past `index.refresh_interval`, a `?refresh` bulk, and refreshes on replicas, which merge their own segments as Java's replicas do.

Known limits, left for follow-ups:

- Merging off the copy's lock (a lucene-rust primitive that takes a merge out and publishes it later, as `take_flush` does for flushes) would stop bulks from waiting for a merge.
- At the 64 MiB default cap a large shard still ends with many capped segments, so id lookups still grow with shard size, more slowly. Java's default cap is 5 GiB.
- Soft-deleted documents are not retained by a merge (`index.soft_deletes.retention_lease` and its operation history are not ported for stock copies, as [stock-local-engine](../stock-local-engine/SPEC.md) records); a merge drops them as a hybrid shard's does, so peer recovery of operations below the safe commit relies on the translog.
- Native vector indices (`faiss`) admit their own memory during a merge, outside the private pool before a writer gate is shared.
- No merge counters are exported for stock copies yet (`_stats` merges stay zero).

No new setting: stock copies follow the existing node switch `serverless.writer.merge.enabled` (on by default), the index's merge policy and the node's merge cap.

Not changed: any request, answer, translog or Lucene format; a copy's documents. Segment counts and sizes differ from before.

## Acceptance criteria

- AC-1: a stock shard whose schema merges keeps at most twice a tier of segments across 24 refreshes of one document each, asks the gate, and finds every document by id; one that does not merge keeps one segment a refresh (`crates/stock-engine/tests/engine_merging.rs`).
- AC-2: a member with merging off builds no `StockMerging`; with it on, a copy merges by the node's settings unless its index's merge policy sets them in the applied state at that refresh, a `max_merged_segment` above the node's cap merging at the cap, and a policy of another index with the same name (another UUID) is ignored; the member's own gate grants one merge at a time and nothing past twice the cap, and a gate shared later is the one asked (`crates/node/src/stock/stock_shards/merging.rs` tests).
- AC-5: a copy that merged reopens at its global checkpoint with exactly the operations at or below it (`crates/stock-engine/tests/engine_merging.rs`); a copy opened through `StockShards` with merging keeps at most 16 segments across 24 refreshes, 24 without (`a_copy_the_member_opens_merges_its_segments`).
- AC-3: the node's stock tests pass (`cargo test -p oss-node --all-features --lib stock`).
- AC-4: on the rig, the data node bench at 1 shard (800,000 documents, 6 clients) indexes faster than main with the same binary pair, with search p99 and peak memory recorded (`scripts/stock-rig/bench/datanode.py --binary`, provisional).

## S3 request budget

None: stock copies are on local disk; no object-store call is added or removed.
