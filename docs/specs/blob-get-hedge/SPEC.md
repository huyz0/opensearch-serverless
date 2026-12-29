# Hedged GETs on page-cache misses

## Serves

Roadmap: read tail latency. Principles: [S3 requests are the bill](../../principles.md#cost-s3-requests-are-the-bill) and [switches and defaults](../../principles.md#switches-and-defaults). Reuses the node log's PUT hedge rule (`serverless.wal.node_log.hedge_after_millis`: the delay is the larger of the setting and the 95th percentile of recent requests, scaled by size).

## Change

- `oss-blob` gains `HedgedGets<S>`, a `BlobStore` wrapper whose `get` of a bounded range sends the same ranged GET a second time when the first has not answered within the hedge delay, and answers with whichever lands first. Every other call forwards unchanged.
- The delay logic (`HedgeDelay`) moves from `oss-writer` to `oss-blob` so both crates share it; the writer's behaviour is unchanged.
- The node wraps the reader's store (the one the page cache misses go through) in `HedgedGets`. The page cache itself, and lucene-rust, are untouched: a hit never reaches the store, so only a miss can be hedged.
- Two dynamic cluster settings: `serverless.store.get_hedge.enabled` (default `false`) and `serverless.store.get_hedge.after_millis` (default 50, the delay before enough requests have been seen to take their 95th percentile).
- Not in this change: hedging whole-object GETs (their size is unknown), HEADs, LISTs or PUTs (the node log hedges its own), and turning the switch on by default.

How it works. A hedged GET stages its range in memory (at most `MAX_HEDGE_BYTES`, 1 MiB) so that the caller's sink is fed by exactly one leg, whole, after it landed: the sink never sees a byte twice and a failed leg is not seen. Legs run on a small pool of worker threads, started when none is idle and ended after 30 s without a leg (so an idle node holds none); the caller waits on a channel. The staging bytes are reserved from the node's `Transport` pool before they are allocated, and a GET that cannot reserve, or finds `MAX_IN_FLIGHT` hedged GETs already running, goes through unhedged. A deterministic answer (`NotFound`, `InvalidRange`, `InvalidArgument`) ends the call at once. The loser is left to finish; nothing waits for it.

## Acceptance criteria

- AC-1: with the switch off, a GET sends exactly the requests the inner store would, starts no thread, and returns the same bytes; every other call forwards unchanged.
- AC-2: with the switch on and a first GET that answers inside the delay, exactly one request is sent, and the bytes equal the inner store's.
- AC-3: with the first GET held past the delay, a second identical request is sent, the call returns the second's bytes while the first is still held, exactly 2 GET-class requests are recorded, and the hedge counters read sent 1, won 1.
- AC-4: when the first answers after the second was sent, the call returns that answer and the counters read sent 1, won 0.
- AC-5: when the first leg fails and a second was sent, the second's bytes are returned; when both fail, the error is returned; when no second was sent, the first's error is returned at once.
- AC-6: `NotFound` and `InvalidRange` return after exactly one request without waiting for the delay.
- AC-7: a whole-object GET, a range over `MAX_HEDGE_BYTES`, a range the pool cannot reserve, and a GET made while `MAX_IN_FLIGHT` hedged GETs run, each send exactly one request and start no thread; none fails.
- AC-8: the legs' requests are attributed to the caller's request scope (`oss_blob::cost`), as the node log's hedge does.
- AC-9: the staging reservation returns to the budget when both legs are done, on success, failure and hedge.
- AC-10: `apply` reads both settings from a snapshot, a change takes effect on the next GET, a value out of bounds keeps the one in force, and the settings are dynamic, registered, and default to off and 50.
- AC-11: `HedgeDelay` in `oss-blob` answers what the writer's did: zero when off, the setting until requests are seen, then the larger of the setting and the 95th percentile, scaled by size over the median size; the node log's tests still pass unchanged.
- AC-12: latency-injected run (emulator with a seeded 2% slow tail, never real S3): with the switch on, p99 is lower than with it off, extra GETs are at most 10% of GETs, and no other measured quantity worsens beyond its note in the evidence. This one is a measurement, run by `cargo test -p oss-blob --release --features emulator --test it hedge_get_bench:: -- --ignored --nocapture`; the default flips only if it shows a win, and it is provisional (emulator, WSL2-class sandbox).

## Test plan

Each AC is a test in `crates/blob/tests/it/hedge_get.rs` (emulator holds decide which leg answers first), written and seen red before `HedgedGets` exists. AC-8 catches a leg thread that drops the scope; AC-9 a reservation leaked by the loser; AC-7 a path that allocates or spawns past a bound. AC-10 lives with the node (`crates/node`), AC-11 with the moved unit tests.

## S3 request budget

| Operation | Switch off | Switch on |
|---|---|---|
| ranged GET on a cache miss | 1 GET-class | 1, plus 1 more when no answer within the delay: at most about 5% of GETs once 128 have been seen (the 95th percentile), more only while the store's tail is wider than its recent past |
| everything else | unchanged | unchanged |

No LIST, no PUT, no request on an idle index, no background request. Requests scale with GETs that miss, not with documents, indices or time. CPU: one leg on a pooled worker a hedged-range GET plus one copy of at most 1 MiB; measured in the evidence (a thread a leg measured about twice the pool's CPU).

## Switch

`serverless.store.get_hedge.enabled`, default `false`, dynamic. Flipped on by default only when AC-12 shows a p99 win with extra GETs inside the bound and no CPU or memory downside worth a setting; otherwise it stays a setting.

## Risks

- Staging delays a GET's first byte to its last: for a range of at most 1 MiB, the same total, but a sink that could overlap work with the body no longer does. The bench reports p50.
- Legs on a node serving thousands of misses a second: `MAX_IN_FLIGHT` bounds them and falls back to unhedged; the pool keeps thread starts off the miss path.
- Switching the hedge off while a GET is between its check and its delay: a zero delay means no hedge, so no second request is sent.
- The delay's samples are hedged-path answers, so the 95th percentile can sit below the unhedged one and the rate can exceed 5% while the tail widens.
- A tail that is the store's throttling, not a slow request, is made worse by a second request. The throttle answer is not hedged away: a `Throttled` or `Busy` leg waits for the other and never sends a third.
