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

### Merges run without the copy's lock (setting, off by default)

A merge runs inside the refresh, under the copy's lock, as the hybrid writer's does, and bulks and searches wait for it. Java merges on its own threads (`ConcurrentMergeScheduler`). With the node setting `serverless.writer.merge.stock_off_lock` (read at start, default `false`) a stock copy's merge runs off the lock instead (option B of the design brief, chosen by two independent reviews; the brief asked for one worker thread per member, this runs a thread per merge taken, which the merge gate bounds the same way):

- lucene-rust `IndexWriter::take_merge` / `TakenMerge::run` / `publish_merge` (lucene-rust PR 1110): take the merge holding the writer, run it without the writer, publish it holding the writer again. Deletes and doc-value updates the sources take meanwhile are carried onto the merged segment. Sweeps keep the merge's files. Rollback, `delete_all` and close cancel it.
- `oss-shard-engine` `Shard::taking_merges`: the refresh only marks a merge due. `Shard::take_merge` picks it under the same gate and admission as a merge in place, and returns a `ShardMerge` that holds the gate's guard until it is published or discarded. The run fsyncs the merged files before it returns, so the commit that names them has little left to sync. `publish_merge` puts the segment in place and makes the next merge due at once, as Lucene's scheduler starts the next merge when one ends.
- `oss-stock-engine`: `Schema::takes_merges`. `LocalShard::merge_due`, `take_merge`, `publish_merge`, `cancel_merge`, `retry_refused_merge`. A published merge is committed by the copy's next write, before its id lookups (`commit_merged`; not beside a taken flush in flight), or by a flush, never by a refresh: searches see the same documents either way, so they never wait for that commit. Id lookups read the last commit, so the commit is what makes the merge pay: without it off-lock merges measured slower than merges in the refresh, and committing on the merge thread instead made searches after the load wait for it. A failed or refused merge does not fail the copy.
- Node `stock_shards` `merge_runs.rs`: after each use of a copy's engine holding its lock (`Slot::with`, `with_group`, `with_primary`; a search starts none), a due merge is taken and run on a thread of its own, published holding the copy after any segment a bulk builds is in place, and the next due merge is started at once. One merge runs per copy at a time.
- Shutting a copy, resetting it to its global checkpoint, starting a recovery over it, or dropping it first ends its merge, holding the copy: it aborts the run (the next write fails), waits for it, cancels the merge in the writer, and deletes what the run wrote, before another writer on the directory could reuse the merged segment's name.
- A merge the gate refused is due again at the copy's next upkeep tick, not only at its next commit. The upkeep flushes a copy no longer written that holds an uncommitted merge, as Java's `EngineMergeScheduler.afterMerge` flushes an inactive shard.

Why off by default (two independent reviews, both for a setting off by default): measured, it indexes faster and searches after the load have the same p99, but searches during the load have a higher p99 (and a much lower worst case); the "no search regression" rule for a default does not hold. Turning it on needs a quieter measurement, write p99 and a fix for the during-load p99 (likely the merge thread's CPU beside queries, or the bulk that commits a merge holding the copy).

Known limits, left for follow-ups:

- One merge per copy at a time; Java's scheduler can run several on one shard.
- A run notices an abort at its next write. Shut, reset, recovery and drop wait for it holding the copy, so a merge that computes long without writing (a native graph build) holds them that long. Java's close also waits for its merges.
- A clean shut flushes before it ends the merge, so a merge that ran but was not yet published is discarded rather than kept.
- At the 64 MiB default cap a large shard still ends with many capped segments, so id lookups still grow with shard size, more slowly. Java's default cap is 5 GiB.
- Soft-deleted documents are not retained by a merge (`index.soft_deletes.retention_lease` and its operation history are not ported for stock copies, as [stock-local-engine](../stock-local-engine/SPEC.md) records); a merge drops them as a hybrid shard's does, so peer recovery of operations below the safe commit relies on the translog.
- Native vector indices (`faiss`) admit their own memory during a merge, outside the private pool before a writer gate is shared.
- No merge counters are exported for stock copies yet (`_stats` merges stay zero).

Settings: stock copies follow the node switch `serverless.writer.merge.enabled` (on by default), the index's merge policy and the node's merge cap; `serverless.writer.merge.stock_off_lock` (off by default) moves their merges off the lock.

Not changed: any request, answer, translog or Lucene format; a copy's documents. Segment counts and sizes differ from before.

## Acceptance criteria

- AC-1: a stock shard whose schema merges keeps at most twice a tier of segments across 24 refreshes of one document each, asks the gate, and finds every document by id; one that does not merge keeps one segment a refresh (`crates/stock-engine/tests/engine_merging.rs`).
- AC-2: a member with merging off builds no `StockMerging`; with it on, a copy merges by the node's settings unless its index's merge policy sets them in the applied state at that refresh, a `max_merged_segment` above the node's cap merging at the cap, and a policy of another index with the same name (another UUID) is ignored; the member's own gate grants one merge at a time and nothing past twice the cap, and a gate shared later is the one asked (`crates/node/src/stock/stock_shards/merging.rs` tests).
- AC-5: a copy that merged reopens at its global checkpoint with exactly the operations at or below it (`crates/stock-engine/tests/engine_merging.rs`); a copy opened through `StockShards` with merging keeps at most 16 segments across 24 refreshes, 24 without (`a_copy_the_member_opens_merges_its_segments`).
- AC-3: the node's stock tests pass (`cargo test -p oss-node --all-features --lib stock`).
- AC-6: a stock shard takes the merge a refresh made due and merges nothing in the refresh itself; while the taken merge runs on another thread, the shard indexes, updates, deletes and refreshes; the publish carries the update and the delete; a refresh leaves it uncommitted and the next write commits it; a cancelled merge fails at its first write and its discard leaves the directory as it was; a merge the gate refused is due again only on retry, and taken then; after a publish the next merge is due at once (`crates/stock-engine/tests/engine_merging.rs`).
- AC-7: on a member, a merge taken after a refresh waits before it runs while the copy takes bulks and refreshes and nothing is merged; let go, it is published, and the next write commits fewer segments, every document live; on a copy past its idle flush the upkeep commits it once; the setting reads from the cluster register at start and defaults off (`merge_runs_tests.rs`, `persisted_merge_tests.rs`).
- AC-8: shutting a copy, or resetting it to its global checkpoint, while its merge waits to run ends the merge: nothing is published, the shut leaves no file the merge wrote, and the reset copy merges again (`merge_runs_tests.rs`).
- AC-9: on the rig, the data node bench at 1 shard (800,000 documents, 6 clients) with merges off the lock indexes at least as fast as with merges in the refresh, with search p99 after the load, search latency during the load, and peak memory recorded (`scripts/stock-rig/bench/datanode.py --binary`, provisional).
- AC-4: on the rig, the data node bench at 1 shard (800,000 documents, 6 clients) indexes faster than main with the same binary pair, with search p99 and peak memory recorded (`scripts/stock-rig/bench/datanode.py --binary`, provisional).

## S3 request budget

None: stock copies are on local disk; no object-store call is added or removed.
