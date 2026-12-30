# Stock shards on a Rust node: a copy's upkeep between requests

## Serves

[ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md), milestone M4 acceptance: a stock copy on a Rust member is kept between requests as Java's scheduled tasks keep a shard. Until now nothing flushed a copy unless a user asked: the translog grew without bound, a copy idle for hours kept every operation since its last flush, a Rust primary never told its copies the global checkpoint once writes stopped (a Java replica's global checkpoint stayed one bulk behind), and a searched copy refreshed only inside a search.

## Change

- `crates/stock-engine/src/engine/periodic.rs`: `LocalShard::should_periodically_flush` (`InternalEngine.shouldPeriodicallyFlush`: the translog since the last flush's commit at least the threshold, and a flush now would leave less behind), `should_roll_translog_generation` and `roll_translog_generation` (`Translog.shouldRollGeneration`, `InternalEngine.rollTranslogGeneration`). `Translog::size_in_bytes_by_min_gen` and `current_size_in_bytes`.
- `crate::byte_size` (moved from the merge policy) reads a byte size setting.
- `crates/node/src/stock/stock_shards/upkeep.rs`: one `stock-upkeep` thread looks at every open copy each second, under the copy's lock:
  - a flush once `index.translog.flush_threshold_size` (512mb) is passed, else a roll past `index.translog.generation_threshold_size` (64mb) (`IndexShard.afterWriteOperation`);
  - a flush of a copy written nothing for five minutes (`IndexingMemoryController`, `indices.memory.shard_inactive_time`'s default; a static Java node setting, kept a constant); a copy first seen with operations no flush committed (replayed at open, or recovered) starts its idle clock, as Java marks a shard active when it opens;
  - a refresh, each `index.refresh_interval`, of a copy searched within `index.search.idle.after` (30s), or of any copy when the index sets `index.refresh_interval` (Java's `scheduledRefresh` skips a search-idle shard only when the interval is not set); a copy searched less is refreshed by its next search, as a Java search-idle shard is;
  - on a primary in primary mode and not handing off, every 30 seconds (`index.global_checkpoint_sync.interval`, which Java registers only in tests), `maybeSyncGlobalCheckpoint`: once every operation is under the global checkpoint, a sync is owed if another in-sync copy knows an older global checkpoint, and the primary's translog is synced first if it lags, as the sync's primary phase does.
  A copy whose engine fails in any of these is let go and reported, as any request that fails it.
- `crates/node/src/stock/stock_shards/gcp_sync.rs`: the owed syncs go over a bounded queue (1,024; a primary is queued once until sent; a full queue waits for the next interval) to a `stock-gcp-sync` thread that sends `indices:admin/seq_no/global_checkpoint_sync[r]` to every tracked copy under a primary operation permit (so no relocation hand-off overlaps it and a relocated primary sends none), each copy waited for at most 30 seconds; answers move the primary's view of each copy; a copy that fails is left as it is (the base `ReplicasProxy`).
- Both threads hold the copies only while they work, and end once the member drops them.

## Acceptance criteria

- AC-1: The engine asks one flush once the translog since the last flush passes the threshold, none after it, and a roll of a large open generation; a failed engine asks none and refuses a roll.
- AC-2: The upkeep flushes a copy past its threshold once, rolls a large generation, flushes a copy idle for five minutes once an idle spell (a copy first seen with uncommitted operations too), and leaves a recovering or closed copy alone.
- AC-3: Only a copy searched within the search-idle window, or any copy of an index that sets its refresh interval, is refreshed in the background, at most once each refresh interval, never at `-1`; the refresh opens a new reader.
- AC-4: A primary with a copy that lags its global checkpoint is owed a sync once an interval, queued once until sent; the sync's replica phase names the copy and the global checkpoint, and once answered nothing more is owed. A primary alone, or one handing off, owes none, and a relocated primary sends none.
- AC-5: An index's settings are read, unset or unreadable ones default.
- AC-6: A copy whose upkeep flush fails its engine is let go and recorded lost.
- AC-7: On the stock rig, a Rust primary with a Java replica, a 64 KiB flush threshold and 5,000 writes: the Java replica's global checkpoint reaches the last write with no write after it, and the member's translog is trimmed to at most twice the threshold (`rig_upkeep.py`). The build before this change fails it.

## Test plan

AC-1: `crates/stock-engine/tests/engine_periodic.rs`. AC-2 to AC-6: `crates/node/src/stock/stock_shards/upkeep_tests.rs`. AC-7: `rig_upkeep.py` against `rig.py up --nodes 2`.

## S3 request budget

Unchanged: stock copies are on local disk. A pass reads only memory unless a flush, roll, refresh or sync is due; a sync is one transport request a copy every 30 seconds at most, only after writes.

## Switch

Behind `serverless.node.stock_shards` (off by default), as every stock copy. No switch of its own: Java does all of this unconditionally.

## Risks

- One thread flushes serially, under each copy's lock: a slow flush delays the next copies' upkeep by as long and holds that copy's requests meanwhile, as a user flush does (Java runs them on its flush pool without blocking indexing).
- One thread sends the syncs: a copy that never answers holds the next primary's sync back up to 30 seconds. A copy that keeps failing a sync logs a warning each interval.
- An index that sets `index.refresh_interval` commits each interval while it takes writes (a refresh here is a Lucene commit).
- A refresh here is a Lucene commit, so a searched copy taking writes commits each refresh interval, as it did through its searches before.
- `index.translog.durability: async` is still synced per request, as before.
- A panic in a pass is logged and the next pass runs; a copy that panics every pass is never kept.
- Writes are seen by the change of the highest sequence number at each pass, so the idle clock starts up to a second late.
