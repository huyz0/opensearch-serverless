# Results: how long a lost zone's copies take to come back

Provisional: emulator numbers from one sandbox, every node in one process, scaled down. They compare cells run the same way; they are not absolute.

> ⚠️ **Corrected (2026-12-10).** Every row above "On the fixed rig" ran on a rig with two faults, so those rows and their readings do not stand:
> - The pace setting was written without a unit (`8388608`), which stock's byte-size parser refuses, so holders and gates ran at the default 128 MiB/s, not 8 MiB/s. Those copies were bound by the 2 MiB/s stream alone; the "floor" column and the per-publish share used in AC-6 (6 MiB/s) assumed 8 MiB/s.
> - Killing a node sometimes held the rig for about 60 s (the node's drop waited; why was not checked), so the first poll came after the repair had ended. Every row with "pending at" not seen and a repair of about 60 s timed the rig, not the repair: the slice-1 small-shard rows (60.0 s) and the "before R2" rows (60.8, 61.0 s). The claims that R0 cut small-shard repairs from 60 to 10 s and that R2 halved the 96-shard repair are void; other rows may hold part of such a wait.
> - The shards labelled "24 MiB" hold about 48 MiB each (the gate's asks carried 47 to 51 MiB).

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
- **R0** reads those chunks 16 at a time. The repair then ended 10.0 to 11.1 s after the kill for small shards and 31.6 to 32.1 s for 24 MiB shards (three shards copied). Whole GETs fell to about 4,800 to 5,300, only because the cells were shorter (the rig's and the nodes' own background reads), not because the walk read less: R0 makes the same reads, one a chunk (shown by the unit test in crates/cluster/tests/it/holdings/parallel.rs, not by these rows).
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

## On the fixed rig

Run on 2026-12-10 with the rig fixed (the pace written as `8388608b`, so holders copy at 8 MiB/s; kills on their own threads (`Cluster::kill_detached`), so the clock starts at the kill and polls run through the drops; a fill's refresh that outlasts the client's 30 s read timeout asked again). The shards labelled "24 MiB" hold about 48 MiB each. `RECOPY_MEASURE_REPEAT=2`.

While re-running, the rig showed repair asks refused about 3 s after they were sent, as "transport authentication outside the time window": a holder checks a request's signed time when a worker takes it from the lane's queue, and a node's window was its lease TTL (3 s in the rig, 60 s by default, settable down to 3 s). Asks queued longer on the two-worker bulk lane were refused, the walk counted the shard short and waited 10 s before walking again. The fix: a node's window is its lease TTL but never below the copy confirm deadline cap (60 s), a no-op at the default lease (two design reviews; judging the signed time by arrival was tried first and backed out after the code review showed it let a queued replay through). Rows "R2 + window floor" carry it; the R2 and before-R2 rows below ran with the window at the rig's 3 s lease.

| code | shards | load | run | pending at s | repaired at s | floor s | range GETs | GETs / DELETEs | MiB read | walk copied | publish before p50 / p99 ms (n) | during p50 / p99 ms (n) |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| R2 + window floor | 24 x 1 MiB | on | 0 | 3.2 | 12.7 | 0.6 | 108 | 4869 / 38 | 20.7 | 10 | 224 / 300 (17) | 226 / 296 (15) |
| R2 + window floor | 24 x 1 MiB | on | 1 | 3.2 | 12.2 | 0.6 | 104 | 4904 / 37 | 20.7 | 10 | 221 / 294 (17) | 217 / 297 (14) |
| R2 + window floor | 8 x "24" (~48) MiB | on | 0 | 3.7 | 34.5 | 4.4 | 79 | 5251 / 50 | 142.7 | 3 | 222 / 322 (17) | 228 / 296 (39) |
| R2 + window floor | 8 x "24" (~48) MiB | on | 1 | 3.7 | 33.5 | 4.4 | 73 | 5358 / 48 | 142.6 | 3 | 224 / 340 (17) | 216 / 334 (38) |
| R2 + window floor | 8 x "24" (~48) MiB | off | 0 | 3.2 | 33.0 | 4.4 | 18 | 4814 / 7 | 142.2 | 3 | - | - |
| R2 + window floor | 8 x "24" (~48) MiB | off | 1 | 3.2 | 32.9 | 4.4 | 21 | 4885 / 7 | 142.3 | 3 | - | - |
| R2 + window floor | 96 x 1 MiB | on | 0 | 2.7 | 19.7 | 2.5 | 239 | 6115 / 72 | 82.5 | 40 | 222 / 322 (17) | 220 / 333 (23) |
| R2 + window floor | 96 x 1 MiB | on | 1 | 3.7 | 18.7 | 2.5 | 240 | 6005 / 73 | 82.5 | 40 | 216 / 345 (17) | 213 / 320 (22) |
| R2 (commit acf4fd1 code) | 96 x 1 MiB | on | 0 | 2.7 | 31.4 | 2.5 | 257 | 5624 / 82 | 82.4 | 40 | 227 / 277 (17) | 223 / 322 (36) |
| R2 (commit acf4fd1 code) | 96 x 1 MiB | on | 1 | 3.2 | 28.8 | 2.5 | 245 | 6076 / 82 | 82.4 | 40 | 220 / 285 (17) | 213 / 321 (33) |
| before R2 (a10f4e9) | 96 x 1 MiB | on | 0 | 2.7 | 14.8 | 2.5 | 214 | 6106 / 69 | 82.3 | 40 | 227 / 309 (17) | 218 / 968 (16) |
| before R2 (a10f4e9) | 96 x 1 MiB | on | 1 | 3.2 | 15.4 | 2.5 | 229 | 6093 / 70 | 82.3 | 40 | 217 / 320 (17) | 225 / 1264 (16) |

Busy refusals, whole resends and failed publishes: none in any row. "Before R2" ran the same rig files over commit a10f4e9's code (its holder checked signed times the same way, behind four workers).

**One stream twice as fast** (`RECOPY_MEASURE_STREAM_MIB=4`, R2 + window floor), an upper bound on what two GETs at a time within one copy (R1 at stock's `max_concurrent_file_chunks` default of 2) could give: it removes the stream bound without adding the runs' first-byte waits or the second GET's requests.

| shards | run | pending at s | repaired at s | range GETs | GETs / DELETEs | during p50 / p99 ms (n) |
|---|---|---|---|---|---|---|
| 8 x "24" (~48) MiB | 0 | 3.2 | 20.6 | 58 | 4995 / 37 | 221 / 323 (24) |
| 8 x "24" (~48) MiB | 1 | 2.7 | 20.2 | 58 | 4936 / 36 | 222 / 315 (23) |
| 96 x 1 MiB | 0 | 3.2 | 15.4 | 236 | 5148 / 69 | 228 / 297 (18) |
| 96 x 1 MiB | 1 | 2.7 | 14.9 | 229 | 5128 / 68 | 214 / 340 (17) |

- **A faster stream shortens these repairs.** The ~48 MiB cells ended at 32.9 to 34.5 s at 2 MiB/s a stream and 20.2 to 20.6 s at 4 MiB/s; the 96 x 1 MiB cell at 18.7 and 19.7 s against 14.9 and 15.4 s. About 48 MiB at 2 MiB/s is 24 s of stream against 6 s at the 8 MiB/s pace, but even at 4 MiB/s the ~48 MiB repair ends far past a pace-bound one (about 3 s pending plus 6 s): what bounds it there is not attributed.
- **R2 against the code before it**, 96 x 1 MiB: gated-publish p99 during the repair 320 and 333 ms (22 and 23 samples) with R2 and the window floor against 968 and 1,264 ms (16 each) before R2; before-kill p99s 309 to 345 ms in all four. The repair took 18.7 and 19.7 s against 14.8 and 15.4 s before R2, and 28.8 and 31.4 s with R2 before the floor. Not attributed: the remaining 4 to 5 s may be the two bulk workers against four, untested.
- **AC-6** (R2 + window floor, 96 x 1 MiB): during-p99 is 11 ms over its run's before-p99 in run 0 (333 against 322) and 25 ms under in run 1 (320 against 345). With the rig's percentile (index n x 99 / 100) every p99 here is the slowest single sample (17 before, 22 or 23 during). Reading "one run at the per-publish share" as the publish's own 16 KiB at 6 MiB/s (about 3 ms), run 0 is not within (+11 ms) and run 1 is; read as one bulk ask's run in flight, both are. The bulk asks of this cell carried 1.7 to 2.5 MiB a shard (from a temporary log of the gate's asks in one run before the window floor, not in these rows), about 280 to 420 ms at 6 MiB/s.
- **Four bulk workers** (`RECOPY_MEASURE_BULK_WORKERS=4`, R2 + window floor, 96 x 1 MiB, two runs): pending at 2.7 and 3.2 s, repaired at 19.6 and 19.7 s, ranged GETs 228 and 247, gated-publish p99 295 and 308 ms during (23 and 22 samples) against 296 and 335 ms before. The same repair time as two workers, so the worker count does not explain the 4 to 5 s against the code before R2 (whether the setting took effect on the holders was not checked beyond its being in the register before the nodes started).
- **Requests.** The rows count the active shard's publishes and the rig's polls with the copies, over cells of different length, so requests per re-copied byte cannot be told apart from them. The faster stream made about as many ranged GETs (58 against 73 to 79; 229 to 236 against 239 to 240).

## Warm spares (R3)

The cell `24 x 1 MiB` with the index's own `index.serverless.copies.spare` at 1 and the cluster's at 0 (row 4, `RECOPY_MEASURE_ONLY=4`), against the same cell with no spare (row 0), two runs each, on 2026-12-10 with commit fa472d4 plus this rig. Before the kill the rig waits up to 60 s for the spares asked to confirm, then reads every node's holdings record: "left bare" counts the shards of `cold` that no node outside the lost zone records, so a zone loss leaves them with no holder. Provisional.

| spare | run | spares asked / confirmed | left bare / held | lost MiB | pending at s | repaired at s | range GETs | MiB read | walk kept | publish before p50 / p99 ms (n) | during p50 / p99 ms (n) |
|---|---|---|---|---|---|---|---|---|---|---|---|
| 1 | 0 | 147 / 27 | 0 / 24 | 39.5 | 3.7 | 12.2 | 81 | 14.6 | 20 | 219 / 292 (17) | 223 / 283 (14) |
| 1 | 1 | 147 / 27 | 0 / 24 | 39.5 | 3.2 | 12.7 | 84 | 14.6 | 20 | 219 / 320 (17) | 224 / 346 (15) |
| 0 | 0 | 0 / 0 | 10 / 24 | 20.0 | 2.7 | 11.7 | 110 | 20.5 | 10 | 225 / 326 (17) | 227 / 286 (14) |
| 0 | 1 | 0 / 0 | 10 / 24 | 20.0 | 3.2 | 11.7 | 105 | 20.5 | 10 | 212 / 286 (17) | 233 / 291 (14) |

- **Before the loss:** with one spare every shard of `cold` was named in a holdings record outside the lost zone (0 of 24 bare, both runs); with none, 10 of 24 were not. The spare is asked in a zone neither the writer nor the counted holder spans. A record names a shard, not a commit, and keeps its line after a release, so this does not show that the surviving holder had the shard's current commit; the writer's own copy is in no record.
- **The repair took as long** (11.7 to 12.7 s): the walk still reads the lost records and asks the live holders for each named shard; `walk kept` counts shards the live holders keep whether the walk copied them or they already held them (20 with spares, as the lost zone recorded twice as many), so it does not show that no copy was made. Bytes served fell from 20.5 to 14.6 MiB and ranged GETs from 105-110 to 81-84; both include the active shard's publishes and the rig's polls, so the share the repair saved is not told apart.
- **Cost:** the lost zone held twice the bytes (39.5 against 20.0 MiB), as every shard kept one more copy. Of 147 spare asks during the fill, 27 confirmed; the fill publishes each shard several times and a spare ask is not waited for, so most were for commits a newer one replaced (not attributed per answer: spare answers are not counted by kind). Since asked never reached confirmed, the rig's wait for the spares ran its full 60 s cap in each spare run.
- Gated publishes of the active index (no spare) kept p99 283 to 346 ms in all four runs.

## Not measured

- A node byte cap; dropped expired asks (not in the node stats).
- Parallel GETs (R1) themselves (only the faster-stream bound above); spare answers by kind (why 120 of 147 spare asks did not confirm).
- What bounds the ~48 MiB repair at a faster stream, and the 4 to 5 s the 96 x 1 MiB repair takes over the code before R2.
- Why a node's drop can wait about a minute (a loop joining past a copy ask's deadline is the guess, not checked).
- A real object store's per-stream rate and tails.
