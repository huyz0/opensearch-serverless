# 0114: Ranged GETs that miss the page cache are hedged behind a setting

**Status:** Accepted after independent review, 2026-12-03 (two reviews of the diff agreed the default stays off and found the wiring test, the off-switch race and the idle worker exit to fix; all fixed)

## Context

A cold search is a chain of ranged GETs, so one slow GET in a few hundred is a slow search: the store's tail, not its median, sets p99. The node log already sends a PUT a second time when it is slow (`serverless.wal.node_log.hedge_after_millis`, the larger of a setting and the 95th percentile of recent PUTs, scaled by size) and measured about 1% extra PUTs for a p99 cut. A read has no such hedge. The page cache sits above `oss-blob`, so a hit never reaches the store and only a miss can be hedged.

## Decision

`oss-blob` gains `HedgedGets`, a store wrapper that, for a ranged GET of at most 1 MiB, sends the same GET a second time when the first has not answered within the delay, and answers with whichever lands first. The delay logic moves from the writer to `oss-blob` (`HedgeDelay`) so both hedges share it. The node wraps only the reader's store.

- **Staging.** Each leg reads its range into a buffer reserved from the `Transport` pool before it is allocated, and the caller's sink is fed from the winner, whole. A sink never sees a byte twice and never sees a leg that failed midway. A GET that cannot reserve, or finds 256 legs in flight, goes through unhedged. A whole-object GET, whose size is unknown, is never hedged.
- **Threads.** Legs run on a small pool of workers started on demand and ended after 30 s idle, so an idle node holds none. A thread a leg measured about twice the CPU of the pool.
- **Errors.** `NotFound`, `InvalidRange`, `InvalidArgument` and `Denied` end the call at once: a second request cannot change them. Any other failure is covered by the second leg if one was sent.
- **Setting.** `serverless.store.get_hedge.enabled` (default `false`) and `serverless.store.get_hedge.after_millis` (default 50), both dynamic cluster settings applied by the node's cluster-settings poll, never an environment variable.

Measured (docs/specs/blob-get-hedge/VERIFIED.md, emulator behind injected latency, provisional): with a seeded 2% 250 ms tail, p99 falls from 250 to 76 ms for 2.2% more GETs and about 0.12 ms more CPU a GET, and p50 is unchanged. With a 10% tail the 95th percentile is the tail, the delay rises to it, and there is no gain for 6% more GETs. A cost that appears in every regime and a benefit only in one is a setting by the Switches rule, so it ships off.

## Consequences

- Off, nothing changes: the same requests, no thread, no allocation.
- On, extra GETs are bounded by the 95th-percentile rule at about 5% once 128 GETs have been seen, and more only while the tail widens faster than the window. They scale with GETs that miss, not with documents, indices or time; no request is made for an idle index.
- A staged range delays the first byte to the last for a hedged GET of at most 1 MiB: the same total, but nothing overlaps.
- Flipping the default needs a measurement against a real tail that the emulator cannot give; this record does not claim one.

## Alternatives rejected

- Hedging at the page cache or in lucene-rust: a second cache path and a change in another repository for what the store wrapper does alone.
- Streaming the first leg to the sink and hedging only before its first byte: the first byte is what a slow GET lacks, but a half-delivered sink cannot be handed to the second leg, and the race after the first byte has no safe loser.
- A thread a leg: measured at about twice the CPU of the pool.
- A fixed delay with no 95th-percentile rule: it would hedge every GET when the store is uniformly slow.
