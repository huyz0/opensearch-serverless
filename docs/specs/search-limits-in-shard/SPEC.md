# Search limits inside a shard

## Serves

[search-limits](../search-limits/SPEC.md) bounds a `_search` between shards: a shard that has begun runs to its end, so a search of one big shard ignored `timeout` and `cancel_after_time_interval`, and a cancel waited for every shard in flight. This slice makes the shard's collecting loops look at the same limits.

## Change

- `Control` (the cancel flag, `cancel_after`, `timeout`) moves to `oss-reader` (`crates/reader/src/stop.rs`); the node re-exports it, so its API is unchanged.
- A shard's search enters an engine scope for the thread (`Control::enter_shard`): the scope carries the search's `cancel_after` and `timeout` as the time left at that moment, and the node's cancel reaches it through the control (`Control::cancel` cancels every scope entered). lucene-rust's collecting loops (scoring windows, aggregation collection, the HNSW walk) look at the scope between windows of documents and stop.
- A `timeout` that passes inside a shard ends its collection and the shard answers what it had; the response says `timed_out: true`, on the coordinated and the one-shard path. A cancel or `cancel_after` inside a shard fails the shard, and the search fails whole with `task_cancelled_exception`, as it does between shards.
- The window of documents between two looks is the persisted dynamic node setting `serverless.search.check_interval_docs`. 0 (the default) keeps the engine's windows: 4,096 documents, doubling to 1,048,576.
- A search with no limit and no cancel enters no scope: `enter_shard` answers `None`. No blob request, no thread, no timer: a look is a few relaxed atomic loads and, with a limit set, one clock read.
- Slices of a shard (`serverless.search.segment_slices`) carry the scope to their threads (lucene-rust's `slices.rs`).
- Changed from [search-limits](../search-limits/SPEC.md): the first shard is asked even when the `timeout` is spent, but it now stops at its first look, so it holds what it collected before then (often nothing).
- Not here: `_msearch` items, `_count`, scroll pages, the fetch phase, a cancel by task id (the sibling "Make searches cancellable tasks" owns it; it calls `Control::cancel`) and a client disconnect.

## Acceptance criteria

- AC-1: a search with no limit and no cancel enters no scope, and its shard counts every document.
- AC-2: a spent `timeout` ends a shard's collection with fewer documents than the shard holds, and the shard guard and the control say it was cut short.
- AC-3: a cancel that reaches a shard after its guard was entered fails the shard.
- AC-4: a spent `cancel_after` fails a shard that is about to collect.
- AC-5: a cancel from another thread reaches the scope of a shard, whichever side of the shard's entry it lands on. How soon a running shard ends after it is in the benchmark below, not a test: a timing assertion flaked on a loaded machine.
- AC-6: a response whose shard was cut by `timeout` says `"timed_out":true`, over one shard and over two; one that was not says `false`.
- AC-7: `serverless.search.check_interval_docs` is a dynamic node integer from 0 to 1,048,576; its value is the window the shard scope carries, and a guard leaves no scope on the thread when dropped.
- AC-8: a search already cancelled enters a scope that is cancelled.
- AC-9: the engine stops a scored segment at its next window after a cancel, ends an aggregation's collection on a cancel as on a deadline, cancels by the clock, and stops an HNSW search walk but never a graph build (lucene-rust PR 791).
- AC-10: the checks cost, on one machine, a bound in the table below: at the default windows within 5% of no limit, with a window of 4,096 or more within 10%; windows under 4,096 are measured and documented as costly.

## S3 request budget

None: the checks read memory and the clock only.

## Switch

The setting above is the knob; a search that sets no limit pays nothing, so there is no switch to turn the check off.

## Measured

Provisional: in-process emulator, 4 cores, release build, 1,000,000 documents in 4 segments, median of 15 runs, `crates/reader/tests/it/search_stop_bench.rs`.

| Search | No limit | N=0 (default) | N=64 | N=256 | N=1024 | N=4096 | N=16384 | N=65536 |
|---|---|---|---|---|---|---|---|---|
| two aggregations over every document | 7.41 ms | +2.1% | +121% | +106% | +100% | +1.2% | +4.1% | +1.9% |
| every document scored (50 words, exact total) | 10.98 ms | +0.6% | +609% | +146% | +28% | -36% | -37% | -37% |

The scored search's baseline is the one segment-wide pass; windows of 4,096 or more were faster than it here, which this spec does not rely on.

Time from the cancel call to the last shard thread ending, a search that runs 5.2 ms (aggregations) or 7.3 ms (scored) when not cancelled, cancelled a fifth of the way in. Without a look inside the shard it ends the rest of the run later (4.1 ms and 5.8 ms).

| Shards (threads) | N | aggregations, median / worst | scored, median / worst |
|---|---|---|---|
| 1 | 0 | 81 µs / 150 µs | 290 µs / 907 µs |
| 1 | 1024 | 45 µs / 128 µs | 31 µs / 331 µs |
| 1 | 16384 | 24 µs / 100 µs | 60 µs / 164 µs |
| 4 | 0 | 178 µs / 434 µs | 1.02 ms / 2.0 ms |
| 4 | 16384 | 141 µs / 1.8 ms | 466 µs / 581 µs |
| 16 | 0 | 757 µs / 2.2 ms | 2.55 ms / 3.0 ms |
| 16 | 16384 | 1.6 ms / 2.3 ms | 1.2 ms / 2.9 ms |

Sixteen threads on four cores wait for a core after the cancel, which is most of that row.

## Tests

`crates/reader/src/{stop_tests,stop_shard_tests}.rs`, `crates/node/tests/it/search_limits.rs`, the lucene-rust tests named in PR 791, and the benchmark `crates/reader/tests/it/search_stop_bench.rs` (ignored; prints the tables).
