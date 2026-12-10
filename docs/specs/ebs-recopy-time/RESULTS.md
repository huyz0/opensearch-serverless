# Results: how long a lost zone's copies take to come back

Provisional: emulator numbers from one sandbox, every node in one process, scaled down. They compare cells run the same way; they are not absolute.

## How it was run

`cargo test --release -p oss-node --all-features --test ebs_recopy_measure -- --ignored --nocapture`, with `RECOPY_MEASURE_REPEAT=2` set (crates/node/tests/ebs_recopy_measure.rs), on 2026-12-10:

- A fresh fleet per cell: six nodes, two in each of three zones, on the S3 emulator behind its HTTP front end with the Java shell's latency profile (GET 20 to 30 ms, PUT 40 to 60 ms). Every node keeps local copies and holds for writers; the rule is two copies in two zones, `enforce`, visibility `owner`, the repair walk on (`serverless.copies.repair: hybrid`), leases of 3 s, a grace of 1 s (the cluster's and each index's), all put in the register before the nodes start.
- Scaled down from S3's tens of MiB/s a stream and 128 MiB/s a node: a GET's body streams at 2 MiB/s in the emulator, and holders copy at `indices.replication.max_bytes_per_sec` 8 MiB/s.
- An index `cold` of 24 shards of about 1 MiB, or 8 of about 24 MiB, filled with hexadecimal documents of 16 KiB and published through the gate. With load on, a writer of a one-shard index `active` writes one document and refreshes (a gated publish) every 500 ms, 15 s before the kill and through the repair.
- Then both nodes of one zone (one holding neither the active writer nor the client's node) are killed. "Pending at" is when the pending repairs register first names a lost node; "repaired at" when it names neither of the lost nodes that held copies (each walk copied its shards up and cleared the record). Both from the kill.
- "Lost MiB" is the bytes in the killed nodes' extents directories (holder copies and their own local copies), so it overstates what the walk must copy: the walk copies the shards the lost holders' records name ("walk copied"). "Floor" is lost bytes / (4 surviving holders x 8 MiB/s), the pace's bound, not the stream's.
- Requests are counted over the kill to the end, cluster-wide, the rig's own reads of the pending register (two a second) included.

## Today's code

| shards | load | run | lost MiB | pending at s | repaired at s | floor s | ratio | range GETs | GETs / DELETEs | MiB read | busy / whole resent | walk copied | publish before p50 / p99 ms (n) | during p50 / p99 ms (n) | publish failed |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| 24 x 1 MiB | on | 0 | 20.0 | 3.2 | 60.0 | 0.6 | 96.2 | 159 | 5845 / 78 | 21.3 | 0 / 0 | 10 | 210 / 296 (17) | 218 / 325 (68) | 0 |
| 24 x 1 MiB | on | 1 | 20.0 | 3.2 | 60.0 | 0.6 | 96.1 | 161 | 5871 / 78 | 21.3 | 0 / 0 | 10 | 221 / 272 (17) | 222 / 303 (68) | 0 |
| 8 x 24 MiB | on | 0 | 141.9 | 2.7 | 78.3 | 4.4 | 17.7 | 126 | 5971 / 89 | 143.1 | 0 / 0 | 3 | 219 / 304 (17) | 218 / 497 (89) | 0 |
| 8 x 24 MiB | on | 1 | 141.9 | 3.2 | 78.9 | 4.4 | 17.8 | 123 | 5982 / 90 | 143.1 | 0 / 0 | 3 | 213 / 300 (17) | 219 / 310 (89) | 0 |
| 8 x 24 MiB | off | 0 | 142.0 | 3.2 | 78.9 | 4.4 | 17.8 | 20 | 5582 / 7 | 142.6 | 0 / 0 | 3 | 0 / 0 (0) | 0 / 0 (0) | 0 |
| 8 x 24 MiB | off | 1 | 141.9 | 3.7 | 79.4 | 4.4 | 17.9 | 21 | 5538 / 7 | 142.5 | 0 / 0 | 3 | 0 / 0 (0) | 0 / 0 (0) | 0 |

## With a record's chunks read 16 at a time (R0)

| shards | load | run | lost MiB | pending at s | repaired at s | floor s | ratio | range GETs | GETs / DELETEs | MiB read | busy / whole resent | walk copied | publish before p50 / p99 ms (n) | during p50 / p99 ms (n) | publish failed |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| 24 x 1 MiB | on | 0 | 19.9 | 2.7 | 10.0 | 0.6 | 16.1 | 100 | 4863 / 35 | 20.7 | 0 / 0 | 10 | 217 / 300 (17) | 217 / 418 (12) | 0 |
| 24 x 1 MiB | on | 1 | 19.9 | 3.7 | 11.1 | 0.6 | 17.8 | 101 | 4809 / 37 | 20.7 | 0 / 0 | 10 | 220 / 324 (17) | 223 / 308 (13) | 0 |
| 8 x 24 MiB | on | 0 | 141.9 | 3.3 | 31.6 | 4.4 | 7.1 | 68 | 5332 / 46 | 142.6 | 0 / 0 | 3 | 220 / 351 (17) | 216 / 347 (36) | 0 |
| 8 x 24 MiB | on | 1 | 141.8 | 3.2 | 31.6 | 4.4 | 7.1 | 69 | 5212 / 47 | 142.5 | 0 / 0 | 3 | 215 / 352 (17) | 212 / 356 (36) | 0 |
| 8 x 24 MiB | off | 0 | 141.9 | 3.2 | 31.6 | 4.4 | 7.1 | 21 | 4872 / 6 | 142.2 | 0 / 0 | 3 | 0 / 0 (0) | 0 / 0 (0) | 0 |
| 8 x 24 MiB | off | 1 | 141.9 | 3.2 | 32.1 | 4.4 | 7.2 | 16 | 4889 / 8 | 142.2 | 0 / 0 | 3 | 0 / 0 (0) | 0 / 0 (0) | 0 |

## Reading

- **The copies were not the slow part.** With today's code a repair ended 60 s after the kill for 20 MiB of small shards and 78 to 79.4 s for 24 MiB shards, against copy floors of 0.6 and 4.4 s. About 5,500 to 6,000 whole GETs were made in each cell's repair, against 20 to 161 ranged GETs for the copies: each lost node's walk reads its record's 1,024 chunks, then reads them again to clear it, one read after another at 20 to 30 ms. That is 2,048 reads a lost node, about 50 s in series; the two lost nodes' walks ran at the same time (about 4,100 reads in all).
- **R0** reads those chunks 16 at a time. The repair then ended 10.0 to 11.1 s after the kill for small shards and 31.6 to 32.1 s for 24 MiB shards (three shards copied). Whole GETs fell to about 4,800 to 5,300, only because the cells were shorter (the rig's and the nodes' own background reads), not because the walk read less: R0 makes the same reads, one a chunk (shown by the unit test in crates/cluster/tests/holdings/parallel.rs, not by these rows).
- **What is left.** For small shards, pending at about 3 s (lease and grace), then about 7 s of walk. For 24 MiB shards, about 28 s after pending for three shards copied by different holders at the same time. One holder copies one shard's runs one GET after another, and a GET streams at 2 MiB/s here, so a 24 MiB shard takes at least 12 s from the stream alone, against 3 s at the 8 MiB/s pace. These copies are bound by one GET at a time, not by the pace: the gain R1 (parallel GETs) is for. The rest of the 28 s is not attributed.
- **Gated publishes during the repair** were unchanged by it in these cells: p50 210 to 223 ms before and during; p99 272 to 352 ms before, 303 to 497 ms during (one cell's 497 ms rests on 89 samples). Busy refusals and whole resends: none. The repair walk uses gates of its own, and here three to ten shards' copies did not contend with one active shard's publishes. The contention R2 is for needs more repair copies than holders' lane workers.

## More repair copies than lane workers (R2)

The cell `96 x 1 MiB` (row 3, `RECOPY_MEASURE_ONLY=3`, `RECOPY_MEASURE_REPEAT=2`), run on 2026-12-10 first with the bulk mark, the bulk lane and the two-class pace (commit 9869895 plus this cell), then on commit a10f4e9 (R0, before R2) with the same rig file. Forty shards' copies were walked, about ten a surviving holder over the repair; the walk copies at most 8 shards at once (`node_concurrent_outgoing_recoveries` unset), two walks together about 4 a holder at a time, against four writers' workers before R2 and two bulk workers with R2. How many asks were queued at once was not measured.

| code | run | lost MiB | pending at s | repaired at s | floor s | ratio | range GETs | GETs / DELETEs | MiB read | busy / whole resent | walk copied | publish before p50 / p99 ms (n) | during p50 / p99 ms (n) | publish failed |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| R2 | 0 | 80.1 | 3.3 | 30.9 | 2.5 | 12.3 | 241 | 5573 / 79 | 82.2 | 0 / 0 | 40 | 228 / 292 (17) | 221 / 307 (35) | 0 |
| R2 | 1 | 80.1 | 3.5 | 31.1 | 2.5 | 12.4 | 248 | 5517 / 83 | 82.3 | 0 / 0 | 40 | 223 / 319 (17) | 219 / 315 (36) | 0 |
| before R2 | 0 | 80.1 | not seen | 60.8 | 2.5 | 24.3 | 284 | 6151 / 109 | 82.7 | 0 / 0 | 40 | 218 / 291 (17) | 221 / 745 (68) | 0 |
| before R2 | 1 | 80.1 | not seen | 61.0 | 2.5 | 24.4 | 283 | 6040 / 109 | 82.6 | 0 / 0 | 40 | 225 / 298 (17) | 220 / 1036 (68) | 0 |

- **Gated publishes during the repair.** Before R2 the active shard's p99 rose from 291 to 298 ms before the kill to 745 and 1,036 ms during the repair (68 samples each), its p50 221 and 220 ms during against 218 and 225 ms before. With R2 the p99 during was 307 and 315 ms against 292 and 319 ms before (35 and 36 samples). AC-6's bound, the no-repair p99 plus one run at the per-publish share (a 16 KiB document at 6 MiB/s, about 3 ms; reading 'one run' as the publish's own; read as one bulk run in flight, about 1 MiB here, about 170 ms, both runs are within it), is not met by its letter in run 0 (+15 ms); the two runs' before-p99s themselves differ by 27 ms, and with the rig's percentile (index n x 99 / 100) every p99 in these rows is the slowest single sample: of 17 before, 35 or 36 during with R2, 68 on the old code.
- **The repair** ended at 30.9 and 31.1 s with R2 against 60.8 and 61.0 s before. Not attributed: the old code's pending repairs register entries were never seen by the rig's 500 ms poll (an empty or unreadable register reads as none; the end was found by the coordinators' cleared counts), so its walk start is unknown; this rig does not show where the 30 s went.
- **Requests.** The same 40 shards walked and the same bytes read (82.2 to 82.7 MiB). Ranged GETs 241 and 248 with R2 against 283 and 284 before, whole GETs 5,517 to 5,573 against 6,040 to 6,151, deletes 79 to 83 against 109: the R2 cells were half as long, and the counts include the active shard's publishes (half as many during) and the rig's polls, so the requests per re-copied byte cannot be told apart from these rows; no row shows more requests with R2. Busy refusals and whole resends: none either way. Dropped expired asks are not counted in the node stats yet, so not printed.

## Not measured

- A node byte cap; dropped expired asks (not in the node stats).
- Parallel GETs (R1), warm spares (R3).
- A real object store's per-stream rate and tails.
