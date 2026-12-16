# 0212: The engine looks at a search's limits inside a shard

**Status:** Accepted after two independent reviews (2026-12-14), each briefed with the diff and not the conclusion; both said accept with fixes, and the fixes are in the pull request.

## Context

[0211](0211-a-search-carries-its-time-limits-in-a-thread-local-control.md) bounded a `_search` between shards and left "checking inside a shard" to a later slice. A search of one big shard, or a cancel that reaches shards already collecting, still ran to the end. lucene-rust already has a per-request `memory::Scope` whose cancel flag and deadline its collecting loops read between windows of documents (the plugin's cancel and `timeout`); this server never entered one.

## Decision

- `Control` moves to `oss-reader` and keeps its API; the node re-exports it. A shard's search calls `Control::enter_shard`, which enters a scope on the thread carrying the time left of `cancel_after` and `timeout`, and registers it so that `Control::cancel` reaches it. No limit and no cancel: no scope.
- lucene-rust gains what the scope lacked ([PR 791](https://github.com/huyz0/lucene-rust/pull/791)): cancel by the clock (`set_cancel_after`), a fixed check window (`set_check_docs`), and `should_stop` (cancel or deadline, never a memory bound) for loops with no error to return: aggregation collection and the HNSW search walk.
- The window is the persisted dynamic node setting `serverless.search.check_interval_docs`, default 0 (the engine's 4,096 documents doubling to 1,048,576). A timeout inside a shard answers partial hits with `timed_out: true`; a cancel fails the search whole.
- No timer thread, no registry beyond the scopes of the shards of one search, no blob request.

## Refused

- Checking in the reader's own wrapper collector: a match-all count or a selective query that scans many documents and collects few never reaches the collector, and the collector cannot end the segment's loop.
- Cancelling by a thread that flips flags at the deadline: a thread for a limit most searches never set.
- A smaller default window: measured +100% on aggregations at 64 to 1,024 documents, against +1 to +2% at the engine's windows.

## Consequences

- A cancel ends a one-shard search in tens to hundreds of microseconds instead of the rest of the run; over many shards it ends when each thread gets a core.
- A window under 4,096 documents costs, by the measurements in [the spec](../specs/search-limits-in-shard/SPEC.md); the setting's text says so.
- The reader and writer share no new dependency; the node's `search_stop.rs` keeps the settings.

## Reviews

Both reviews agreed on the Scope design and refused the collector wrapper and the timer thread. Fixes taken: a cancelled filtered kNN fell back to an exact scan (now keeps the walk's hits and the scan stops, lucene-rust); a test that a cut aggregation pass caches nothing; a cancel racing the entry of a shard; the window handed to `enter_shard` instead of a process-wide static, asked only when a limit is set; the timing test replaced by a race test, the time to end left to the benchmark.
