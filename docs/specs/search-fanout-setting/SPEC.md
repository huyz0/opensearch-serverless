# Search fan-out: the width is a setting

## Serves

A search over N shards asks them with `fanout::run` at a width fixed at 8 (`shards.min(8)`, crates/node/src/coordinate.rs). An index with 100 shards is read in 13 waves, and each wave is a few sequential blob round trips, so a wide cold index pays roughly `ceil(shards / 8)` times one shard's latency (estimated from the code, not measured). The width multiplies worker threads, in-flight blob reads and request buffers, so raising a default needs a measurement; making it a setting does not.

## Decision

Two independent reviews, briefed with the code and the options (leave, setting, shared pool, parallel msearch) and not a conclusion, agreed: make the width a setting now with the default unchanged at 8; do not build a node-wide pool (nested fan-outs deadlock unless every caller keeps working itself, which the current design already does; the benefit is unproven); change the default only after a measurement; parallel `_msearch` last, behind its own setting. Both also flagged that the request scope cost capture should carry a splitting scope.

- `serverless.search.fanout.shards`: node scope, dynamic, default 16 (8 before 2026-12-05), 1 to 64. Read at each search.
- `fanout::run` carries the caller's whole request scope (`capture_scope`/`enter_scope`), so a splitting scope reaches its helper threads. Searches only ever hold a single-request scope today, so this changes nothing observable now.
- No request, format or memory-reservation change: the same calls overlap differently.

## Acceptance criteria

- AC-1: at the default width, behaviour and every existing test are unchanged.
- AC-2: a search makes the same number of requests and reports the same totals at widths 1, 8 and 64.
- AC-3: width 1 asks the shards one after another and a wider width overlaps them (the round-trip depth is lower), with a delay on each call.
- AC-4: helper threads of a fan-out carry a splitting request scope.

## Measurement before any default changes

On the in-process emulator with injected latency (provisional numbers): indexes of 8, 32 and 128 shards, cold and warm, with 1 and 32 concurrent searches; at widths 8, 16 and 32 record p50 and p99, peak threads, peak `RequestBodies` in use, peak in-flight reads, with request counts equal. Raise the default only if wide cold p99 improves by a clear margin (at least a quarter) with no rise in refusals or in narrow searches' p99 under load.

## Measurement result and default change

Emulator, 20 ms a blob call, provisional (`fanout_measure.rs`, ignored tests). Requests are equal at every width. An earlier run that seemed to read fewer requests at width 32 and up had a 16-buffer pool with no wait, so shards failed with "no I/O buffer free"; the measurement pool now queues as the assembled node does.

- 128 cold shards, ample buffers, width 1/8/16/32/64: 5429/695/363/203/128 ms.
- Production pool (16 buffers, 5 s wait), 128 shards, one search: width 8 691 ms, 16 360, 32 369. With 64 buffers width 32 is 201. Eight concurrent searches: 708/397/396.
- A one-shard search started while 4 or 8 wide searches run: p50 710/729 ms at width 8, 375/391 at 16, 378/397 at 32 (16 buffers); no failures. A wider fan-out shortens the wait, it does not add one.
- 32 concurrent searches: the same 16 refused at every width.

Two independent reviews agreed 16 is the target and that the narrow-search measurement decides; it shows no rise, so the default is 16 and the pool stays at 16 buffers (more buffers only help width 32 and cost memory; not done). Not measured: peak threads and memory. The setting stays at 8 for anyone who wants the old behaviour.

- AC-5: unset, the width is 16, and 8 is still a setting away.

## Parallel `_msearch`: what the items cost today

Emulator, 20 ms a blob call, provisional (`fanout_measure.rs`, ignored tests). `_msearch` runs its items one after another.

- Items over one index: only the first is cold. 1, 4 and 16 identical one-shard items took 65, 65 and 65 ms cold, and 1, 1 and 3 ms again warm with no requests. A batch over one index gains nothing from parallelism.
- Items over different cold one-shard indexes: 1, 4 and 16 items took 65, 252 and 1075 ms with 3 requests each, about 65 ms an index. The same searches sent as concurrent requests took 64, 65 and 254 ms.

So a parallel `_msearch` would help only a batch over several different cold indexes, by up to its width (the 16-item concurrent run shows the storage buffer pool and the server's own limits already bound that). It stays unbuilt: two of three independent reviews said build later, because the 16-buffer storage pool and the memory of ordered responses need admission by shard width first. Revisit when real traffic shows batches over many cold indexes.
