# Quorum write log: measured results

All numbers are **provisional**: one sandbox VM (4 vCPUs, its own disk), in-process replicas, emulated cross-AZ round trips and emulated S3 latency. They compare the two logs under the same emulation; they say nothing absolute about EC2, EBS or S3. They decide nothing ([SPEC](SPEC.md) M4).

## Measurement 1: write latency and throughput

Run 2026-12-09 on commit 233b139 plus the slice-5a harness, rustc 1.97.1, release build:

```bash
QUORUM_MEASURE_SECS=3 cargo test -q --release -p oss-writer --all-features --test it \
  quorum_log::measure::write -- --ignored --nocapture
```

Setup (`crates/writer/tests/it/quorum_log/measure/write.rs`):

- **Quorum log:** window 0 (the default) and ack timeout 2 s (the default). The writer's replica and four peer replicas run in one process, each a journal on the same sandbox disk, each fsyncing its groups. Each peer call sleeps an exponential draw around the round-trip mean (0.5 ms or 2 ms); each thread draws from its own generator, so the distribution repeats run to run and the individual draws do not. Bandwidth and queueing on the wire are not modelled. "One peer 50 ms" makes one of the epoch's two peers answer around a 50 ms mean.
- **Zero S3:** every quorum run asserts that its node-log store (the S3 emulator) saw no request. The register is not on that store: it is an in-memory `StateStore` with no latency and no meter here. An open epoch writes the register once, before the timed part. Register latency and CAS counts come with the takeover measurement (sub-slice 5b).
- **S3 log:** the in-process S3 emulator, PUTs 20 ms plus up to 20 ms (or up to 80 ms) uniform jitter, window 100 ms (the smallest `serverless.wal.node_log.window_millis` allows), no PUT budget (the default). GET latency is not set: the write path makes no GET.
- **Writers:** closed loop, each committing one record to its own shard and waiting for the ack. With think time, each pauses an exponential draw around 20 ms between commits.
- **`async` bound:** on `ebs` indices `async` is acked as `request` is, so no `async` path exists. The row runs the quorum log with peers at round trip 0: the ack waits for the own copy's append and fsync and the first peer's (both peers append and fsync, all on the same disk). That bounds from above what an ack that skips the network could reach. It is not the per-ack split of own fsync against fastest peer that the spec describes (not built). A faithful `async` that also skips the fsync would be lower still.
- **CPU:** process user plus system seconds from `/proc/self/stat`, for the whole process (all five replicas and the emulator included). Ticks are 10 ms, so runs with few acks show one tick or none (the S3 log rows). Read it as rough.
- **acks** is the sample count. Rows with fewer than about 100 acks (the S3 log at 1 writer, about 20) have p99 equal to the max: read those p99s as the max of a small sample.
- **Peer runs / 1k acks** counts calls to any peer, both peers together; **PUTs / 1k acks** counts S3 PUTs.

No commit failed in any configuration (`failed 0` on every line). An earlier run with the test rig's 500 ms ack timeout failed commits at 64 writers in the `async` bound row, where sandbox fsync stalls reach 300 to 600 ms (see max). That timeout is a test value; the production default is 2 s.

**Affected by a finding (see "Finding: entry headers grow with the unpublished span" below).** These runs publish nothing for 3 s, so every quorum entry's header grows through the run, the more so with more writers (8 or 64 shards) and more entries (0.5 ms rows). The quorum rows' throughput, p99 and peer bytes are therefore pessimistic against steady state and depend on run length. They are to be rerun once the format is fixed. The S3 log rows (about 30 blobs a run) are barely affected. **Rerun after the fix:** see "Measurement 1, rerun after the format fix" below; the tables here are the run before it.

### What the run shows

- **Latency.** At a 2 ms round trip, closed loop, the quorum log acks 200 B records in 1.5 to 4.6 ms p50 and 6.5 to 11.3 ms p99 (16 KiB: up to 5.3 ms p50 and 13.9 ms p99 at 64 writers). The S3 log acks in 129 ms p50 and 139 ms p99 (151 and 190 ms with the slower PUTs): its 100 ms window plus a PUT, whatever the load.
- **Throughput.** Closed loop, the S3 log gives each writer one ack per window, about every 130 ms (8 acks/s per writer). The quorum log gives 553 acks/s for one writer at 2 ms (an ack about every round trip, window 0) and 12,600 for 64 writers (about 200 a writer: there the writers share windows and the CPU).
- **Requests.** The S3 log spends 1,000 PUTs per 1,000 acks for one writer and 15.6 for 64 (one PUT a window, about 7.7 a second). The quorum log makes no request to the node-log store. Its peer calls range from about 2,000 per 1,000 acks (one writer with think time: each ack goes to both peers alone) down to 24 (64 writers, 16 KiB, one slow peer). Their cost is cross-AZ bytes, measured in 5c.
- **One slow peer is hidden; the race between two fast peers is lost.** With one of the two peers around 50 ms, nothing near 50 ms reaches the ack: the ack rides on the other peer. What goes is the benefit of taking the faster of two. With exponential round trips of mean 2 ms, the faster of two has a 1 ms mean (p99 about 4.6 ms); one peer alone has p99 2 ms x ln 100 = 9.2 ms. Measured at one writer, 2 ms: p99 6.5 ms with both peers fast, 10.0 ms with one slow, and peer runs fall from 1,560 to 1,050 per 1,000 acks (the slow peer still gets runs, each carrying about 50 ms of entries, so far fewer). Closed loop, throughput drops 12 to 26% at 2 ms, and up to 24% at 0.5 ms, where two runs did not drop at all (64 writers with 200 B: 16,600 to 17,500 acks/s; 8 writers with 16 KiB). At 0.5 ms the p99 rise is small (8 writers: 3.5 to 4.4 ms). With think time, throughput is set by the writers and barely moves. Real round trips are not exponential, so the size of this effect on EC2 is not known from here.
- **`async` bound.** At 1 and 8 writers the bound is 0.18 and 1.1 ms p50, under the 2 ms round trip. At 64 writers it is barely faster than a 0.5 ms round trip (2.9 against 3.4 ms p50): there the limit is the 4-vCPU sandbox and three journals (own and both peers) fsyncing on one disk, not the network.
- **Max.** Single acks of 240 to 610 ms appear in a few 8- and 64-writer runs, with fast and slow peers alike and in the round-trip-0 row. They match the sandbox disk's fsync stalls, not the peers. EBS fsync is not timed here (measurement 5 counts fsyncs, it does not time them).

### 200 B records, closed loop (no think time)

| Log | Writers | acks | acks/s | p50 ms | p99 ms | max ms | S3 PUTs or peer runs / 1k acks | CPU s / 1k acks |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| quorum, rtt 2 ms | 1 | 1661 | 553 | 1.48 | 6.46 | 10.51 | 1560.5 runs | 0.397 |
| quorum, rtt 2 ms, one peer 50 ms | 1 | 1237 | 412 | 1.87 | 9.97 | 13.91 | 1051.7 runs | 0.331 |
| quorum, rtt 0.5 ms | 1 | 4688 | 1562 | 0.55 | 1.96 | 3.21 | 1662.1 runs | 0.282 |
| quorum, rtt 0.5 ms, one peer 50 ms | 1 | 3656 | 1218 | 0.66 | 2.88 | 5.21 | 1015.9 runs | 0.268 |
| `async` bound (rtt 0) | 1 | 14855 | 4950 | 0.18 | 0.37 | 21.22 | 1983.6 runs | 0.245 |
| S3 log, PUT 20+20 ms | 1 | 24 | 8 | 129.39 | 138.87 | 138.87 | 1000.0 PUTs | 0.417 |
| S3 log, PUT 20+80 ms | 1 | 20 | 7 | 151.32 | 189.32 | 189.32 | 1000.0 PUTs | 0.000 |
| quorum, rtt 2 ms | 8 | 6976 | 2325 | 3.00 | 9.99 | 56.04 | 331.4 runs | 0.139 |
| quorum, rtt 2 ms, one peer 50 ms | 8 | 5690 | 1891 | 3.57 | 13.27 | 19.82 | 213.0 runs | 0.116 |
| quorum, rtt 0.5 ms | 8 | 15350 | 5111 | 1.52 | 3.52 | 6.79 | 371.3 runs | 0.152 |
| quorum, rtt 0.5 ms, one peer 50 ms | 8 | 11729 | 3907 | 1.66 | 4.39 | 407.05 | 211.4 runs | 0.124 |
| `async` bound (rtt 0) | 8 | 19102 | 6058 | 1.09 | 2.46 | 378.42 | 414.4 runs | 0.185 |
| S3 log, PUT 20+20 ms | 8 | 192 | 62 | 129.41 | 138.89 | 138.94 | 125.0 PUTs | 0.104 |
| S3 log, PUT 20+80 ms | 8 | 160 | 53 | 151.13 | 189.50 | 189.70 | 125.0 PUTs | 0.063 |
| quorum, rtt 2 ms | 64 | 37993 | 12606 | 4.61 | 11.32 | 72.10 | 44.2 runs | 0.071 |
| quorum, rtt 2 ms, one peer 50 ms | 64 | 33572 | 11153 | 5.07 | 15.61 | 27.86 | 27.0 runs | 0.057 |
| quorum, rtt 0.5 ms | 64 | 49974 | 16600 | 3.40 | 6.60 | 241.66 | 50.1 runs | 0.070 |
| quorum, rtt 0.5 ms, one peer 50 ms | 64 | 52770 | 17509 | 3.42 | 8.66 | 15.08 | 26.9 runs | 0.065 |
| `async` bound (rtt 0) | 64 | 47708 | 15846 | 2.85 | 6.75 | 538.77 | 55.0 runs | 0.067 |
| S3 log, PUT 20+20 ms | 64 | 1536 | 495 | 129.61 | 139.07 | 139.19 | 15.6 PUTs | 0.026 |
| S3 log, PUT 20+80 ms | 64 | 1280 | 425 | 151.29 | 189.67 | 189.81 | 15.6 PUTs | 0.031 |

### 200 B records, 20 ms mean think time

| Log | Writers | acks | acks/s | p50 ms | p99 ms | max ms | S3 PUTs or peer runs / 1k acks | CPU s / 1k acks |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| quorum, rtt 2 ms | 1 | 150 | 50 | 1.11 | 4.64 | 5.05 | 1960.0 runs | 0.533 |
| quorum, rtt 2 ms, one peer 50 ms | 1 | 127 | 42 | 1.96 | 8.61 | 12.03 | 1267.7 runs | 0.551 |
| quorum, rtt 0.5 ms | 1 | 143 | 48 | 0.58 | 3.25 | 3.50 | 1993.0 runs | 0.559 |
| quorum, rtt 0.5 ms, one peer 50 ms | 1 | 138 | 46 | 0.77 | 7.13 | 19.03 | 1326.1 runs | 0.362 |
| `async` bound (rtt 0) | 1 | 140 | 47 | 0.38 | 0.73 | 4.00 | 2000.0 runs | 0.429 |
| S3 log, PUT 20+20 ms | 1 | 20 | 7 | 131.30 | 138.91 | 138.91 | 1000.0 PUTs | 0.500 |
| S3 log, PUT 20+80 ms | 1 | 18 | 6 | 151.18 | 189.32 | 189.32 | 1000.0 PUTs | 0.000 |
| quorum, rtt 2 ms | 8 | 1046 | 340 | 2.15 | 9.01 | 11.97 | 1460.8 runs | 0.516 |
| quorum, rtt 2 ms, one peer 50 ms | 8 | 1001 | 331 | 2.92 | 13.42 | 20.31 | 847.2 runs | 0.400 |
| quorum, rtt 0.5 ms | 8 | 1144 | 374 | 0.81 | 2.69 | 6.46 | 1841.8 runs | 0.621 |
| quorum, rtt 0.5 ms, one peer 50 ms | 8 | 1154 | 377 | 0.99 | 3.30 | 4.43 | 1005.2 runs | 0.416 |
| `async` bound (rtt 0) | 8 | 1179 | 387 | 0.43 | 1.02 | 5.42 | 1979.6 runs | 0.526 |
| S3 log, PUT 20+20 ms | 8 | 183 | 61 | 115.11 | 138.52 | 138.87 | 125.7 PUTs | 0.109 |
| S3 log, PUT 20+80 ms | 8 | 159 | 52 | 131.98 | 189.20 | 189.40 | 125.8 PUTs | 0.063 |
| quorum, rtt 2 ms | 64 | 7998 | 2532 | 3.42 | 16.20 | 33.85 | 272.8 runs | 0.179 |
| quorum, rtt 2 ms, one peer 50 ms | 64 | 7753 | 2522 | 4.12 | 14.28 | 18.34 | 150.8 runs | 0.123 |
| quorum, rtt 0.5 ms | 64 | 8680 | 2806 | 1.66 | 3.64 | 6.57 | 568.7 runs | 0.311 |
| quorum, rtt 0.5 ms, one peer 50 ms | 64 | 8624 | 2775 | 1.78 | 5.05 | 10.00 | 298.2 runs | 0.226 |
| `async` bound (rtt 0) | 64 | 9043 | 2782 | 0.76 | 4.63 | 316.73 | 1076.3 runs | 0.318 |
| S3 log, PUT 20+20 ms | 64 | 1547 | 495 | 111.38 | 136.99 | 138.90 | 16.2 PUTs | 0.039 |
| S3 log, PUT 20+80 ms | 64 | 1517 | 485 | 106.43 | 180.89 | 196.20 | 18.5 PUTs | 0.046 |

### Every configuration

Columns: log, writers, record size, mean think time, network or PUT latency, acks counted, acks/s, MB/s of record payload, p50, p99 and max ack wait, S3 PUTs or peer runs per 1,000 acks, CPU seconds per 1,000 acks, failed commits.

```text
quorum         w1 200B think 0us rtt 0.5ms        n   4688     1562 acks/s    0.31 MB/s p50    0.55 p99    1.96 max    3.21 ms  runs  1662.1/1k acks  cpu 0.282 s/1k acks  failed 0
quorum slow    w1 200B think 0us rtt 0.5ms        n   3656     1218 acks/s    0.24 MB/s p50    0.66 p99    2.88 max    5.21 ms  runs  1015.9/1k acks  cpu 0.268 s/1k acks  failed 0
quorum         w1 200B think 0us rtt 2.0ms        n   1661      553 acks/s    0.11 MB/s p50    1.48 p99    6.46 max   10.51 ms  runs  1560.5/1k acks  cpu 0.397 s/1k acks  failed 0
quorum slow    w1 200B think 0us rtt 2.0ms        n   1237      412 acks/s    0.08 MB/s p50    1.87 p99    9.97 max   13.91 ms  runs  1051.7/1k acks  cpu 0.331 s/1k acks  failed 0
async bound    w1 200B think 0us rtt 0            n  14855     4950 acks/s    0.99 MB/s p50    0.18 p99    0.37 max   21.22 ms  runs  1983.6/1k acks  cpu 0.245 s/1k acks  failed 0
s3 log         w1 200B think 0us put 20+20ms      n     24        8 acks/s    0.00 MB/s p50  129.39 p99  138.87 max  138.87 ms  PUTs  1000.0/1k acks  cpu 0.417 s/1k acks  failed 0
s3 log         w1 200B think 0us put 20+80ms      n     20        7 acks/s    0.00 MB/s p50  151.32 p99  189.32 max  189.32 ms  PUTs  1000.0/1k acks  cpu 0.000 s/1k acks  failed 0
quorum         w1 200B think 20000us rtt 0.5ms    n    143       48 acks/s    0.01 MB/s p50    0.58 p99    3.25 max    3.50 ms  runs  1993.0/1k acks  cpu 0.559 s/1k acks  failed 0
quorum slow    w1 200B think 20000us rtt 0.5ms    n    138       46 acks/s    0.01 MB/s p50    0.77 p99    7.13 max   19.03 ms  runs  1326.1/1k acks  cpu 0.362 s/1k acks  failed 0
quorum         w1 200B think 20000us rtt 2.0ms    n    150       50 acks/s    0.01 MB/s p50    1.11 p99    4.64 max    5.05 ms  runs  1960.0/1k acks  cpu 0.533 s/1k acks  failed 0
quorum slow    w1 200B think 20000us rtt 2.0ms    n    127       42 acks/s    0.01 MB/s p50    1.96 p99    8.61 max   12.03 ms  runs  1267.7/1k acks  cpu 0.551 s/1k acks  failed 0
async bound    w1 200B think 20000us rtt 0        n    140       47 acks/s    0.01 MB/s p50    0.38 p99    0.73 max    4.00 ms  runs  2000.0/1k acks  cpu 0.429 s/1k acks  failed 0
s3 log         w1 200B think 20000us put 20+20ms  n     20        7 acks/s    0.00 MB/s p50  131.30 p99  138.91 max  138.91 ms  PUTs  1000.0/1k acks  cpu 0.500 s/1k acks  failed 0
s3 log         w1 200B think 20000us put 20+80ms  n     18        6 acks/s    0.00 MB/s p50  151.18 p99  189.32 max  189.32 ms  PUTs  1000.0/1k acks  cpu 0.000 s/1k acks  failed 0
quorum         w1 16384B think 0us rtt 0.5ms      n   3740     1246 acks/s   20.42 MB/s p50    0.68 p99    2.15 max   32.50 ms  runs  1716.0/1k acks  cpu 0.420 s/1k acks  failed 0
quorum slow    w1 16384B think 0us rtt 0.5ms      n   3311     1104 acks/s   18.08 MB/s p50    0.74 p99    2.97 max    6.94 ms  runs  1020.5/1k acks  cpu 0.320 s/1k acks  failed 0
quorum         w1 16384B think 0us rtt 2.0ms      n   1568      522 acks/s    8.56 MB/s p50    1.53 p99    6.99 max   18.34 ms  runs  1584.8/1k acks  cpu 0.446 s/1k acks  failed 0
quorum slow    w1 16384B think 0us rtt 2.0ms      n   1185      395 acks/s    6.47 MB/s p50    1.95 p99    9.32 max   16.81 ms  runs  1054.0/1k acks  cpu 0.397 s/1k acks  failed 0
async bound    w1 16384B think 0us rtt 0          n   8533     2844 acks/s   46.59 MB/s p50    0.34 p99    0.54 max    2.08 ms  runs  1969.5/1k acks  cpu 0.423 s/1k acks  failed 0
s3 log         w1 16384B think 0us put 20+20ms    n     24        8 acks/s    0.13 MB/s p50  129.27 p99  138.88 max  138.88 ms  PUTs  1000.0/1k acks  cpu 0.000 s/1k acks  failed 0
s3 log         w1 16384B think 0us put 20+80ms    n     20        7 acks/s    0.11 MB/s p50  151.39 p99  189.29 max  189.29 ms  PUTs  1000.0/1k acks  cpu 0.500 s/1k acks  failed 0
quorum         w1 16384B think 20000us rtt 0.5ms  n    136       45 acks/s    0.74 MB/s p50    0.75 p99    1.57 max    5.48 ms  runs  1992.6/1k acks  cpu 0.809 s/1k acks  failed 0
quorum slow    w1 16384B think 20000us rtt 0.5ms  n    153       51 acks/s    0.83 MB/s p50    0.77 p99    2.42 max    2.66 ms  runs  1307.2/1k acks  cpu 0.458 s/1k acks  failed 0
quorum         w1 16384B think 20000us rtt 2.0ms  n    119       40 acks/s    0.65 MB/s p50    1.35 p99    5.33 max    7.74 ms  runs  1991.6/1k acks  cpu 0.588 s/1k acks  failed 0
quorum slow    w1 16384B think 20000us rtt 2.0ms  n    149       49 acks/s    0.81 MB/s p50    1.66 p99   10.90 max   12.24 ms  runs  1335.6/1k acks  cpu 0.537 s/1k acks  failed 0
async bound    w1 16384B think 20000us rtt 0      n    133       44 acks/s    0.72 MB/s p50    0.45 p99    0.98 max    1.17 ms  runs  2000.0/1k acks  cpu 0.451 s/1k acks  failed 0
s3 log         w1 16384B think 20000us put 20+20ms n     21        7 acks/s    0.11 MB/s p50  129.57 p99  138.81 max  138.81 ms  PUTs  1000.0/1k acks  cpu 0.476 s/1k acks  failed 0
s3 log         w1 16384B think 20000us put 20+80ms n     19        6 acks/s    0.10 MB/s p50  151.18 p99  189.36 max  189.36 ms  PUTs  1000.0/1k acks  cpu 0.526 s/1k acks  failed 0
quorum         w8 200B think 0us rtt 0.5ms        n  15350     5111 acks/s    1.02 MB/s p50    1.52 p99    3.52 max    6.79 ms  runs   371.3/1k acks  cpu 0.152 s/1k acks  failed 0
quorum slow    w8 200B think 0us rtt 0.5ms        n  11729     3907 acks/s    0.78 MB/s p50    1.66 p99    4.39 max  407.05 ms  runs   211.4/1k acks  cpu 0.124 s/1k acks  failed 0
quorum         w8 200B think 0us rtt 2.0ms        n   6976     2325 acks/s    0.46 MB/s p50    3.00 p99    9.99 max   56.04 ms  runs   331.4/1k acks  cpu 0.139 s/1k acks  failed 0
quorum slow    w8 200B think 0us rtt 2.0ms        n   5690     1891 acks/s    0.38 MB/s p50    3.57 p99   13.27 max   19.82 ms  runs   213.0/1k acks  cpu 0.116 s/1k acks  failed 0
async bound    w8 200B think 0us rtt 0            n  19102     6058 acks/s    1.21 MB/s p50    1.09 p99    2.46 max  378.42 ms  runs   414.4/1k acks  cpu 0.185 s/1k acks  failed 0
s3 log         w8 200B think 0us put 20+20ms      n    192       62 acks/s    0.01 MB/s p50  129.41 p99  138.89 max  138.94 ms  PUTs   125.0/1k acks  cpu 0.104 s/1k acks  failed 0
s3 log         w8 200B think 0us put 20+80ms      n    160       53 acks/s    0.01 MB/s p50  151.13 p99  189.50 max  189.70 ms  PUTs   125.0/1k acks  cpu 0.063 s/1k acks  failed 0
quorum         w8 200B think 20000us rtt 0.5ms    n   1144      374 acks/s    0.07 MB/s p50    0.81 p99    2.69 max    6.46 ms  runs  1841.8/1k acks  cpu 0.621 s/1k acks  failed 0
quorum slow    w8 200B think 20000us rtt 0.5ms    n   1154      377 acks/s    0.08 MB/s p50    0.99 p99    3.30 max    4.43 ms  runs  1005.2/1k acks  cpu 0.416 s/1k acks  failed 0
quorum         w8 200B think 20000us rtt 2.0ms    n   1046      340 acks/s    0.07 MB/s p50    2.15 p99    9.01 max   11.97 ms  runs  1460.8/1k acks  cpu 0.516 s/1k acks  failed 0
quorum slow    w8 200B think 20000us rtt 2.0ms    n   1001      331 acks/s    0.07 MB/s p50    2.92 p99   13.42 max   20.31 ms  runs   847.2/1k acks  cpu 0.400 s/1k acks  failed 0
async bound    w8 200B think 20000us rtt 0        n   1179      387 acks/s    0.08 MB/s p50    0.43 p99    1.02 max    5.42 ms  runs  1979.6/1k acks  cpu 0.526 s/1k acks  failed 0
s3 log         w8 200B think 20000us put 20+20ms  n    183       61 acks/s    0.01 MB/s p50  115.11 p99  138.52 max  138.87 ms  PUTs   125.7/1k acks  cpu 0.109 s/1k acks  failed 0
s3 log         w8 200B think 20000us put 20+80ms  n    159       52 acks/s    0.01 MB/s p50  131.98 p99  189.20 max  189.40 ms  PUTs   125.8/1k acks  cpu 0.063 s/1k acks  failed 0
quorum         w8 16384B think 0us rtt 0.5ms      n  12734     3904 acks/s   63.96 MB/s p50    1.57 p99    3.49 max  351.40 ms  runs   368.5/1k acks  cpu 0.171 s/1k acks  failed 0
quorum slow    w8 16384B think 0us rtt 0.5ms      n  12081     4024 acks/s   65.93 MB/s p50    1.62 p99    4.73 max  329.16 ms  runs   206.7/1k acks  cpu 0.142 s/1k acks  failed 0
quorum         w8 16384B think 0us rtt 2.0ms      n   7038     2344 acks/s   38.40 MB/s p50    3.07 p99    9.47 max   41.80 ms  runs   326.8/1k acks  cpu 0.168 s/1k acks  failed 0
quorum slow    w8 16384B think 0us rtt 2.0ms      n   5613     1870 acks/s   30.65 MB/s p50    3.48 p99   14.41 max   29.58 ms  runs   212.0/1k acks  cpu 0.151 s/1k acks  failed 0
async bound    w8 16384B think 0us rtt 0          n  17238     5181 acks/s   84.89 MB/s p50    1.09 p99    2.42 max  471.62 ms  runs   410.9/1k acks  cpu 0.180 s/1k acks  failed 0
s3 log         w8 16384B think 0us put 20+20ms    n    192       62 acks/s    1.02 MB/s p50  129.65 p99  139.22 max  139.52 ms  PUTs   125.0/1k acks  cpu 0.104 s/1k acks  failed 0
s3 log         w8 16384B think 0us put 20+80ms    n    160       53 acks/s    0.87 MB/s p50  151.42 p99  189.50 max  189.51 ms  PUTs   125.0/1k acks  cpu 0.062 s/1k acks  failed 0
quorum         w8 16384B think 20000us rtt 0.5ms  n   1178      385 acks/s    6.31 MB/s p50    0.71 p99    3.65 max   20.20 ms  runs  1826.0/1k acks  cpu 0.492 s/1k acks  failed 0
quorum slow    w8 16384B think 20000us rtt 0.5ms  n   1150      380 acks/s    6.23 MB/s p50    0.92 p99    6.78 max   11.83 ms  runs   978.3/1k acks  cpu 0.365 s/1k acks  failed 0
quorum         w8 16384B think 20000us rtt 2.0ms  n   1059      350 acks/s    5.74 MB/s p50    2.27 p99    8.70 max   10.74 ms  runs  1459.9/1k acks  cpu 0.491 s/1k acks  failed 0
quorum slow    w8 16384B think 20000us rtt 2.0ms  n    995      330 acks/s    5.41 MB/s p50    3.03 p99   14.67 max   20.38 ms  runs   832.2/1k acks  cpu 0.352 s/1k acks  failed 0
async bound    w8 16384B think 20000us rtt 0      n   1201      393 acks/s    6.44 MB/s p50    0.47 p99    1.07 max   15.46 ms  runs  1973.4/1k acks  cpu 0.533 s/1k acks  failed 0
s3 log         w8 16384B think 20000us put 20+20ms n    183       61 acks/s    1.00 MB/s p50  117.09 p99  138.05 max  139.16 ms  PUTs   125.7/1k acks  cpu 0.164 s/1k acks  failed 0
s3 log         w8 16384B think 20000us put 20+80ms n    164       53 acks/s    0.86 MB/s p50  128.49 p99  189.48 max  189.58 ms  PUTs   128.0/1k acks  cpu 0.122 s/1k acks  failed 0
quorum         w64 200B think 0us rtt 0.5ms       n  49974    16600 acks/s    3.32 MB/s p50    3.40 p99    6.60 max  241.66 ms  runs    50.1/1k acks  cpu 0.070 s/1k acks  failed 0
quorum slow    w64 200B think 0us rtt 0.5ms       n  52770    17509 acks/s    3.50 MB/s p50    3.42 p99    8.66 max   15.08 ms  runs    26.9/1k acks  cpu 0.065 s/1k acks  failed 0
quorum         w64 200B think 0us rtt 2.0ms       n  37993    12606 acks/s    2.52 MB/s p50    4.61 p99   11.32 max   72.10 ms  runs    44.2/1k acks  cpu 0.071 s/1k acks  failed 0
quorum slow    w64 200B think 0us rtt 2.0ms       n  33572    11153 acks/s    2.23 MB/s p50    5.07 p99   15.61 max   27.86 ms  runs    27.0/1k acks  cpu 0.057 s/1k acks  failed 0
async bound    w64 200B think 0us rtt 0           n  47708    15846 acks/s    3.17 MB/s p50    2.85 p99    6.75 max  538.77 ms  runs    55.0/1k acks  cpu 0.067 s/1k acks  failed 0
s3 log         w64 200B think 0us put 20+20ms     n   1536      495 acks/s    0.10 MB/s p50  129.61 p99  139.07 max  139.19 ms  PUTs    15.6/1k acks  cpu 0.026 s/1k acks  failed 0
s3 log         w64 200B think 0us put 20+80ms     n   1280      425 acks/s    0.09 MB/s p50  151.29 p99  189.67 max  189.81 ms  PUTs    15.6/1k acks  cpu 0.031 s/1k acks  failed 0
quorum         w64 200B think 20000us rtt 0.5ms   n   8680     2806 acks/s    0.56 MB/s p50    1.66 p99    3.64 max    6.57 ms  runs   568.7/1k acks  cpu 0.311 s/1k acks  failed 0
quorum slow    w64 200B think 20000us rtt 0.5ms   n   8624     2775 acks/s    0.56 MB/s p50    1.78 p99    5.05 max   10.00 ms  runs   298.2/1k acks  cpu 0.226 s/1k acks  failed 0
quorum         w64 200B think 20000us rtt 2.0ms   n   7998     2532 acks/s    0.51 MB/s p50    3.42 p99   16.20 max   33.85 ms  runs   272.8/1k acks  cpu 0.179 s/1k acks  failed 0
quorum slow    w64 200B think 20000us rtt 2.0ms   n   7753     2522 acks/s    0.50 MB/s p50    4.12 p99   14.28 max   18.34 ms  runs   150.8/1k acks  cpu 0.123 s/1k acks  failed 0
async bound    w64 200B think 20000us rtt 0       n   9043     2782 acks/s    0.56 MB/s p50    0.76 p99    4.63 max  316.73 ms  runs  1076.3/1k acks  cpu 0.318 s/1k acks  failed 0
s3 log         w64 200B think 20000us put 20+20ms n   1547      495 acks/s    0.10 MB/s p50  111.38 p99  136.99 max  138.90 ms  PUTs    16.2/1k acks  cpu 0.039 s/1k acks  failed 0
s3 log         w64 200B think 20000us put 20+80ms n   1517      485 acks/s    0.10 MB/s p50  106.43 p99  180.89 max  196.20 ms  PUTs    18.5/1k acks  cpu 0.046 s/1k acks  failed 0
quorum         w64 16384B think 0us rtt 0.5ms     n  33709    11185 acks/s  183.26 MB/s p50    4.74 p99   10.06 max  417.41 ms  runs    44.6/1k acks  cpu 0.105 s/1k acks  failed 0
quorum slow    w64 16384B think 0us rtt 0.5ms     n  30359    10084 acks/s  165.22 MB/s p50    4.70 p99   13.15 max  543.02 ms  runs    24.0/1k acks  cpu 0.099 s/1k acks  failed 0
quorum         w64 16384B think 0us rtt 2.0ms     n  28563     9491 acks/s  155.51 MB/s p50    5.29 p99   13.89 max  429.13 ms  runs    41.3/1k acks  cpu 0.089 s/1k acks  failed 0
quorum slow    w64 16384B think 0us rtt 2.0ms     n  21068     6988 acks/s  114.49 MB/s p50    6.27 p99   21.22 max  573.61 ms  runs    23.6/1k acks  cpu 0.101 s/1k acks  failed 0
async bound    w64 16384B think 0us rtt 0         n  32446    10771 acks/s  176.48 MB/s p50    4.64 p99    9.14 max  608.77 ms  runs    45.8/1k acks  cpu 0.105 s/1k acks  failed 0
s3 log         w64 16384B think 0us put 20+20ms   n   1536      492 acks/s    8.06 MB/s p50  130.08 p99  139.91 max  140.06 ms  PUTs    15.6/1k acks  cpu 0.052 s/1k acks  failed 0
s3 log         w64 16384B think 0us put 20+80ms   n   1280      422 acks/s    6.91 MB/s p50  152.37 p99  190.77 max  192.31 ms  PUTs    15.6/1k acks  cpu 0.070 s/1k acks  failed 0
quorum         w64 16384B think 20000us rtt 0.5ms n   8314     2701 acks/s   44.25 MB/s p50    1.65 p99    8.27 max  169.23 ms  runs   561.2/1k acks  cpu 0.302 s/1k acks  failed 0
quorum slow    w64 16384B think 20000us rtt 0.5ms n   7274     2339 acks/s   38.33 MB/s p50    1.97 p99    8.50 max  520.14 ms  runs   267.8/1k acks  cpu 0.256 s/1k acks  failed 0
quorum         w64 16384B think 20000us rtt 2.0ms n   7782     2523 acks/s   41.34 MB/s p50    3.67 p99   11.32 max   33.42 ms  runs   266.5/1k acks  cpu 0.227 s/1k acks  failed 0
quorum slow    w64 16384B think 20000us rtt 2.0ms n   7078     2293 acks/s   37.57 MB/s p50    4.97 p99   20.85 max  173.77 ms  runs   131.8/1k acks  cpu 0.199 s/1k acks  failed 0
async bound    w64 16384B think 20000us rtt 0     n   7600     2438 acks/s   39.94 MB/s p50    0.98 p99   16.71 max  491.81 ms  runs   942.1/1k acks  cpu 0.366 s/1k acks  failed 0
s3 log         w64 16384B think 20000us put 20+20ms n   1627      524 acks/s    8.58 MB/s p50  105.04 p99  134.46 max  139.36 ms  PUTs    16.0/1k acks  cpu 0.055 s/1k acks  failed 0
s3 log         w64 16384B think 20000us put 20+80ms n   1460      469 acks/s    7.69 MB/s p50  114.62 p99  182.98 max  189.84 ms  PUTs    17.8/1k acks  cpu 0.062 s/1k acks  failed 0
```

## Finding: entry headers grow with the unpublished span

Found building measurement 2, 2026-12-09, same build plus the takeover harness:

```bash
QUORUM_MEASURE_RECORDS=5000,10000,20000,40000 cargo test -q --release -p oss-writer \
  --all-features --test it quorum_log::measure::takeover -- --ignored --nocapture
```

8 writers commit 200 B records to 4 shards, each writer taking the shards in turn, over the quorum log (window 0, peers at a jittered 2 ms). Nothing is published. Then the writer stops and a successor closes the log (seals, one register write; the register waits like S3, reads 10 ms plus up to 5 ms uniform, writes 20 plus up to 20) and replays the four shards one take at a time, dropping what the reader kept after each, as a writer's take does. It checks that the records replayed are the ones logged. The fill overshoots the target by up to 7 records (each writer finishes its last commit). Each row is one run: the 50 ms slow survivor is one exponential draw per call, so its rows vary (its close ranges from 99 to 272 ms, and at 40,000 records its replay made twice the peer reads of the other two cases).

| Records | Seconds of load | Entries | Writer journal | Bytes an entry | Close (crash) | Replay: crash | zone lost | zone lost, one survivor slow | Peer bytes read (crash) |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 5,007 | 2.1 | 1,021 | 10.8 MB | 10.6 KB | 61 ms | 0.06 s | 0.04 s | 0.36 s | 42.8 MB |
| 10,007 | 4.1 | 2,020 | 38.5 MB | 19.1 KB | 80 ms | 0.17 s | 0.14 s | 0.72 s | 152.7 MB |
| 20,007 | 8.4 | 4,120 | 159.7 MB | 38.8 KB | 84 ms | 3.6 s | 3.5 s | 99 s | 336.8 MB |
| 40,007 | 17.5 | 8,202 | 612.0 MB | 74.6 KB | 71 ms | 8.9 s | 8.0 s | 400 s | 1,014.5 MB |

The records themselves are about 1 KB an entry. **Bytes an entry double each time the span doubles, so the journal grows with the square of the span.** The cause: each entry's header carries the per-shard index of every unpublished run of ordinals (`index` in `crates/format/src/node_log`, the format the S3 log shares with the Java shell). A shard missing from one entry starts a new run, so the index grows with every unpublished entry. The quorum committer sends the whole encoded entry, header included, to each peer and its own replica, so the growth reaches the network, the fsyncs and the takeover's reads. ADR 0901 (section on the frame contract) has the replica keep "the window header's running index, sent once per frame": the build follows the ADR, and the ADR did not foresee the growth. The fix has to change that contract.

- **Replay.** Each take reads the span again (peer bytes read are about four times the journal at 5,000 and 10,000 records, one read per shard). Past half the reader's 64 MiB read-ahead bound (`MAX_KEPT`) it reads one entry at a time, so replay jumps between 10,000 and 20,000 records.
- **One slow survivor.** When the writer's zone is lost and one survivor answers around 50 ms, one-entry reads go to that survivor, and replay takes 99 s at 20,000 records and 400 s at 40,000. The reader keeps reading from the replica that served last and does not prefer the faster one. This is a second finding, for the reader.
- **The S3 log** has the same index but writes about 10 blobs a second against about 490 quorum entries a second here, an estimated 50 times fewer; a busy S3 window usually holds every shard, so its runs split less still. With publishing about once a second, runs are trimmed and stay short in both logs; the growth matters while publishing lags or stalls.
- **The spec's sizes** (one minute of load, about 139,500 records, and ten times that) extrapolate by the square law to about 7 GB a replica for the first. They were not run. On a long publish stall, entries would eventually exceed the largest frame and the log would stop taking writes (not run).
- **Close** does not depend on the span: 61 to 95 ms, and 99 to 272 ms with one survivor slow, when both survivors are needed.
- **The S3 log baseline**, the same records in 600 blobs: fence 63 ms, replay 15.2 s (1,201 reads: GETs, ranged GETs and HEADs, one after another at 10 plus up to 5 ms), whatever the record count.

What follows: the format needs a fix before measurements 2 to 5 mean anything (two reviews, both: record now, fix first, do not simulate publishing). Quorum entries should stop carrying the whole unpublished index, and the reader should not stick to a slow replica. The fix gets its own spec. Measurement 1's quorum rows, and measurements 2 to 5, are to be run after it.

```text
quorum crash             rtt 2.0ms              records     5007 entries    1021 (fill   2.1 s) close     61.3 ms replay     58.4 ms total    119.7 ms replayed     5007  register 3 reads 1 writes, peer 5 reads 42.8 MB, writer journal 10.8 MB
quorum zone lost         rtt 2.0ms              records     5007 entries    1019 (fill   2.0 s) close     76.5 ms replay     42.9 ms total    119.4 ms replayed     5007  register 3 reads 1 writes, peer 6 reads 43.0 MB, writer journal 10.8 MB
quorum zone lost, slow   rtt 2.0ms              records     5007 entries    1012 (fill   2.0 s) close    271.5 ms replay    362.6 ms total    634.1 ms replayed     5007  register 3 reads 1 writes, peer 6 reads 41.3 MB, writer journal 10.4 MB
s3 fence                 put 20+20ms get 10+5ms records     5400 entries     600 (fill   0.0 s) close     63.1 ms replay  15199.5 ms total  15262.6 ms replayed     5400  S3 1 PUTs 1201 reads
quorum crash             rtt 2.0ms              records    10007 entries    2020 (fill   4.1 s) close     79.5 ms replay    174.7 ms total    254.2 ms replayed    10007  register 3 reads 1 writes, peer 13 reads 152.7 MB, writer journal 38.5 MB
quorum zone lost         rtt 2.0ms              records    10007 entries    2041 (fill   4.1 s) close     90.7 ms replay    137.8 ms total    228.6 ms replayed    10007  register 3 reads 1 writes, peer 14 reads 155.1 MB, writer journal 39.1 MB
quorum zone lost, slow   rtt 2.0ms              records    10007 entries    2067 (fill   4.1 s) close    130.1 ms replay    723.3 ms total    853.5 ms replayed    10007  register 3 reads 1 writes, peer 14 reads 162.5 MB, writer journal 40.9 MB
s3 fence                 put 20+20ms get 10+5ms records    10200 entries     600 (fill   0.0 s) close     63.1 ms replay  15185.5 ms total  15248.5 ms replayed    10200  S3 1 PUTs 1201 reads
quorum crash             rtt 2.0ms              records    20007 entries    4120 (fill   8.4 s) close     83.9 ms replay   3611.2 ms total   3695.1 ms replayed    20007  register 3 reads 1 writes, peer 1553 reads 336.8 MB, writer journal 159.7 MB
quorum zone lost         rtt 2.0ms              records    20007 entries    4091 (fill   8.4 s) close     75.2 ms replay   3487.2 ms total   3562.3 ms replayed    20007  register 3 reads 1 writes, peer 1510 reads 320.1 MB, writer journal 154.3 MB
quorum zone lost, slow   rtt 2.0ms              records    20007 entries    4097 (fill   8.5 s) close    194.0 ms replay  99160.6 ms total  99354.6 ms replayed    20007  register 3 reads 1 writes, peer 1983 reads 416.2 MB, writer journal 156.1 MB
s3 fence                 put 20+20ms get 10+5ms records    20400 entries     600 (fill   0.0 s) close     63.0 ms replay  15185.5 ms total  15248.5 ms replayed    20400  S3 1 PUTs 1201 reads
quorum crash             rtt 2.0ms              records    40007 entries    8202 (fill  17.5 s) close     71.1 ms replay   8901.2 ms total   8972.4 ms replayed    40007  register 3 reads 1 writes, peer 3734 reads 1014.5 MB, writer journal 612.0 MB
quorum zone lost         rtt 2.0ms              records    40007 entries    8138 (fill  17.6 s) close     94.6 ms replay   8015.2 ms total   8109.8 ms replayed    40007  register 3 reads 1 writes, peer 3407 reads 1070.4 MB, writer journal 589.0 MB
quorum zone lost, slow   rtt 2.0ms              records    40007 entries    8106 (fill  17.6 s) close     99.4 ms replay 399762.8 ms total 399862.2 ms replayed    40007  register 3 reads 1 writes, peer 7894 reads 1983.0 MB, writer journal 577.5 MB
s3 fence                 put 20+20ms get 10+5ms records    40200 entries     600 (fill   0.0 s) close     63.1 ms replay  15199.0 ms total  15262.1 ms replayed    40200  S3 1 PUTs 1201 reads
```

## After the format fix

The fix is [ebs-quorum-index](../ebs-quorum-index/SPEC.md): quorum entries carry no running index (format version 3), the takeover reader derives it at fence from headers-only reads, asks the fastest replica first, and reads only a shard's own entries and short gaps between them. Both runs below are on commit 283d377, rustc 1.97.1, release build, same commands and setup as above. Provisional sandbox numbers.

### Measurement 2: takeover, rerun

| Records | Entries | Writer journal | Bytes an entry | Close (crash) | Replay: crash | zone lost | zone lost, one survivor slow | Peer bytes read (crash) |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 5,007 | 1,021 | 1.5 MB | 1.47 KB | 96 ms | 0.019 s | 0.019 s | 0.023 s | 6.0 MB |
| 10,007 | 2,018 | 3.0 MB | 1.49 KB | 80 ms | 0.040 s | 0.031 s | 0.039 s | 12.0 MB |
| 20,007 | 4,031 | 6.0 MB | 1.49 KB | 79 ms | 0.069 s | 0.057 s | 0.085 s | 24.0 MB |
| 40,007 | 8,097 | 12.1 MB | 1.49 KB | 86 ms | 0.104 s | 0.106 s | 0.136 s | 48.2 MB |

- **Bytes an entry no longer grow with the span:** 1.5 KB at every size (records about 1 KB, the rest header and frame). At 40,007 records the journal is 12.1 MB against 612 MB before.
- **Replay** grows about linearly (8 times the records, 5.5 times the time): 0.10 s at 40,007 records, against 8.9 s before and 15.2 s for the S3 log (its 1,201 reads one after another). Close plus replay is 0.19 s.
- **One slow survivor** (an exponential wait around a 50 ms mean) costs 0.14 s against 0.11 s at 40,007 records (AC-4 of the fix: within 2x), against 400 s before: the reader measures each replica once, reads from the faster, and probes the other now and then (15 peer reads against 12).
- **Peer bytes read are still about four times the journal**: these 8 writers interleave their 4 shards through the whole span, so each shard's take reads most of it (the fix reads across gaps of up to 16 entries rather than spend a round trip on each run). Shards written apart, or sparse ones, read about their own entries (fix tests). The fence itself reads only headers.
- **Close** is similar to before (it does not depend on the format): 68 to 98 ms, 141 to 310 ms with one survivor slow (before: 61 to 95 ms, 99 to 272 ms).

```text
quorum crash             rtt 2.0ms              records     5007 entries    1021 (fill   2.0 s) close     95.8 ms replay     18.8 ms total    114.6 ms replayed     5007  register 3 reads 1 writes, peer 6 reads 6.0 MB, writer journal 1.5 MB
quorum zone lost         rtt 2.0ms              records     5007 entries    1020 (fill   2.0 s) close     74.0 ms replay     18.8 ms total     92.7 ms replayed     5007  register 3 reads 1 writes, peer 7 reads 5.9 MB, writer journal 1.5 MB
quorum zone lost, slow   rtt 2.0ms              records     5007 entries    1026 (fill   2.0 s) close    191.8 ms replay     22.5 ms total    214.3 ms replayed     5007  register 3 reads 1 writes, peer 7 reads 6.0 MB, writer journal 1.5 MB
s3 fence                 put 20+20ms get 10+5ms records     5400 entries     600 (fill   0.0 s) close     63.0 ms replay  15192.2 ms total  15255.2 ms replayed     5400  S3 1 PUTs 1201 reads
quorum crash             rtt 2.0ms              records    10007 entries    2018 (fill   3.8 s) close     79.5 ms replay     40.2 ms total    119.7 ms replayed    10007  register 3 reads 1 writes, peer 6 reads 12.0 MB, writer journal 3.0 MB
quorum zone lost         rtt 2.0ms              records    10007 entries    2049 (fill   3.9 s) close     67.9 ms replay     31.3 ms total     99.2 ms replayed    10007  register 3 reads 1 writes, peer 7 reads 12.0 MB, writer journal 3.0 MB
quorum zone lost, slow   rtt 2.0ms              records    10007 entries    2043 (fill   3.8 s) close    289.0 ms replay     38.7 ms total    327.7 ms replayed    10007  register 3 reads 1 writes, peer 7 reads 12.0 MB, writer journal 3.0 MB
s3 fence                 put 20+20ms get 10+5ms records    10200 entries     600 (fill   0.0 s) close     63.0 ms replay  15186.4 ms total  15249.4 ms replayed    10200  S3 1 PUTs 1201 reads
quorum crash             rtt 2.0ms              records    20007 entries    4031 (fill   7.8 s) close     78.9 ms replay     68.8 ms total    147.7 ms replayed    20007  register 3 reads 1 writes, peer 6 reads 24.0 MB, writer journal 6.0 MB
quorum zone lost         rtt 2.0ms              records    20007 entries    4060 (fill   7.8 s) close     82.6 ms replay     56.8 ms total    139.4 ms replayed    20007  register 3 reads 1 writes, peer 7 reads 24.1 MB, writer journal 6.1 MB
quorum zone lost, slow   rtt 2.0ms              records    20007 entries    4078 (fill   7.8 s) close    310.0 ms replay     85.2 ms total    395.3 ms replayed    20007  register 3 reads 1 writes, peer 7 reads 24.0 MB, writer journal 6.1 MB
s3 fence                 put 20+20ms get 10+5ms records    20400 entries     600 (fill   0.0 s) close     63.0 ms replay  15194.4 ms total  15257.3 ms replayed    20400  S3 1 PUTs 1201 reads
quorum crash             rtt 2.0ms              records    40007 entries    8097 (fill  15.5 s) close     86.4 ms replay    104.0 ms total    190.4 ms replayed    40007  register 3 reads 1 writes, peer 11 reads 48.2 MB, writer journal 12.1 MB
quorum zone lost         rtt 2.0ms              records    40007 entries    8165 (fill  16.0 s) close     98.2 ms replay    105.6 ms total    203.8 ms replayed    40007  register 3 reads 1 writes, peer 12 reads 48.3 MB, writer journal 12.1 MB
quorum zone lost, slow   rtt 2.0ms              records    40007 entries    8207 (fill  15.5 s) close    141.3 ms replay    135.7 ms total    277.1 ms replayed    40007  register 3 reads 1 writes, peer 15 reads 48.3 MB, writer journal 12.1 MB
s3 fence                 put 20+20ms get 10+5ms records    40200 entries     600 (fill   0.0 s) close     63.0 ms replay  15218.4 ms total  15281.4 ms replayed    40200  S3 1 PUTs 1201 reads
```

### Measurement 1, rerun after the format fix

Each line is one run, in the same layout as "Every configuration" above. Against the run before the fix, the closed-loop 200 B rows:

| Writers | Round trip | acks/s before | after | p50 ms before | after | p99 ms before | after |
|---:|---|---:|---:|---:|---:|---:|---:|
| 1 | 2 ms | 553 | 566 | 1.48 | 1.41 | 6.46 | 6.20 |
| 8 | 2 ms | 2,325 | 2,528 | 3.00 | 2.72 | 9.99 | 9.59 |
| 8 | 0.5 ms | 5,111 | 6,585 | 1.52 | 1.14 | 3.52 | 2.90 |
| 64 | 2 ms | 12,606 | 15,545 | 4.61 | 3.81 | 11.32 | 10.02 |
| 64 | 0.5 ms | 16,600 | 23,852 | 3.40 | 2.60 | 6.60 | 5.43 |
| 64 | 0 (`async` bound) | 15,846 | 33,897 | 2.85 | 1.87 | 6.75 | 3.68 |

- **One writer** barely moves: its entries were small before too (one shard).
- **More writers gain most, with 200 B records:** at 64 writers the quorum log acks 23 to 44% more a second at lower p50 and p99, and the `async` bound more than doubles. Before the fix every entry carried every unpublished shard's runs, so entry bytes, and the bytes each fsync and peer call carried, grew through the 3 s run; now an entry is its own records. With 16 KiB records, where the index was a small part of each entry, the gain is small or absent: at 64 writers and 2 ms one run fell from 9,491 to 8,853 acks/s with p99 13.9 to 18.1 ms, and the `async` bound gained 3%. Single runs on a shared sandbox disk; read these rows as noise around no change.
- **The S3 log rows** are unchanged, as expected (same format, version 2).
- Single acks of 160 to 480 ms still appear in some 16 KiB runs (8 and 64 writers): the sandbox disk's fsync stalls, as before.
- What the earlier run showed about a slow peer mostly holds: at p99 the 50 ms peer is hidden and the faster-of-two race is lost (p99 6.2 against 10.1 ms at one writer, 2 ms). One run's max (8 writers, 16 KiB, think time, 2 ms) is 49.8 ms, at the slow peer's mean: it may have reached that one ack.

```text
quorum         w1 200B think 0us rtt 0.5ms        n   4515     1505 acks/s    0.30 MB/s p50    0.57 p99    2.00 max    6.31 ms  runs  1672.2/1k acks  cpu 0.312 s/1k acks  failed 0
quorum slow    w1 200B think 0us rtt 0.5ms        n   3744     1247 acks/s    0.25 MB/s p50    0.65 p99    2.70 max    4.03 ms  runs  1015.5/1k acks  cpu 0.235 s/1k acks  failed 0
quorum         w1 200B think 0us rtt 2.0ms        n   1700      566 acks/s    0.11 MB/s p50    1.41 p99    6.20 max    8.75 ms  runs  1561.8/1k acks  cpu 0.312 s/1k acks  failed 0
quorum slow    w1 200B think 0us rtt 2.0ms        n   1274      424 acks/s    0.08 MB/s p50    1.76 p99   10.11 max   13.86 ms  runs  1050.2/1k acks  cpu 0.220 s/1k acks  failed 0
async bound    w1 200B think 0us rtt 0            n  15825     5273 acks/s    1.05 MB/s p50    0.17 p99    0.37 max   18.72 ms  runs  1974.8/1k acks  cpu 0.224 s/1k acks  failed 0
s3 log         w1 200B think 0us put 20+20ms      n     24        8 acks/s    0.00 MB/s p50  129.24 p99  138.87 max  138.87 ms  PUTs  1000.0/1k acks  cpu 0.417 s/1k acks  failed 0
s3 log         w1 200B think 0us put 20+80ms      n     20        7 acks/s    0.00 MB/s p50  151.31 p99  189.31 max  189.31 ms  PUTs  1000.0/1k acks  cpu 0.000 s/1k acks  failed 0
quorum         w1 200B think 20000us rtt 0.5ms    n    144       48 acks/s    0.01 MB/s p50    0.58 p99    1.40 max    1.45 ms  runs  1993.1/1k acks  cpu 0.556 s/1k acks  failed 0
quorum slow    w1 200B think 20000us rtt 0.5ms    n    138       46 acks/s    0.01 MB/s p50    0.79 p99    2.64 max   14.25 ms  runs  1246.4/1k acks  cpu 0.507 s/1k acks  failed 0
quorum         w1 200B think 20000us rtt 2.0ms    n    150       50 acks/s    0.01 MB/s p50    1.12 p99    4.44 max    4.95 ms  runs  1960.0/1k acks  cpu 0.467 s/1k acks  failed 0
quorum slow    w1 200B think 20000us rtt 2.0ms    n    127       42 acks/s    0.01 MB/s p50    1.84 p99    8.49 max    8.83 ms  runs  1275.6/1k acks  cpu 0.394 s/1k acks  failed 0
async bound    w1 200B think 20000us rtt 0        n    141       46 acks/s    0.01 MB/s p50    0.38 p99    2.45 max    2.99 ms  runs  2000.0/1k acks  cpu 0.496 s/1k acks  failed 0
s3 log         w1 200B think 20000us put 20+20ms  n     20        7 acks/s    0.00 MB/s p50  131.22 p99  138.83 max  138.83 ms  PUTs  1000.0/1k acks  cpu 0.500 s/1k acks  failed 0
s3 log         w1 200B think 20000us put 20+80ms  n     18        6 acks/s    0.00 MB/s p50  151.21 p99  189.41 max  189.41 ms  PUTs  1000.0/1k acks  cpu 0.000 s/1k acks  failed 0
quorum         w1 16384B think 0us rtt 0.5ms      n   3852     1284 acks/s   21.03 MB/s p50    0.67 p99    2.15 max    6.49 ms  runs  1706.1/1k acks  cpu 0.436 s/1k acks  failed 0
quorum slow    w1 16384B think 0us rtt 0.5ms      n   3222     1074 acks/s   17.59 MB/s p50    0.75 p99    2.88 max    4.41 ms  runs  1021.4/1k acks  cpu 0.391 s/1k acks  failed 0
quorum         w1 16384B think 0us rtt 2.0ms      n   1565      521 acks/s    8.54 MB/s p50    1.57 p99    6.49 max   10.69 ms  runs  1594.2/1k acks  cpu 0.466 s/1k acks  failed 0
quorum slow    w1 16384B think 0us rtt 2.0ms      n   1208      403 acks/s    6.60 MB/s p50    1.85 p99    9.79 max   14.21 ms  runs  1053.0/1k acks  cpu 0.348 s/1k acks  failed 0
async bound    w1 16384B think 0us rtt 0          n   8728     2908 acks/s   47.65 MB/s p50    0.30 p99    0.77 max  111.90 ms  runs  1958.6/1k acks  cpu 0.362 s/1k acks  failed 0
s3 log         w1 16384B think 0us put 20+20ms    n     24        8 acks/s    0.13 MB/s p50  129.33 p99  139.01 max  139.01 ms  PUTs  1000.0/1k acks  cpu 0.417 s/1k acks  failed 0
s3 log         w1 16384B think 0us put 20+80ms    n     20        7 acks/s    0.11 MB/s p50  151.26 p99  189.35 max  189.35 ms  PUTs  1000.0/1k acks  cpu 0.000 s/1k acks  failed 0
quorum         w1 16384B think 20000us rtt 0.5ms  n    137       46 acks/s    0.75 MB/s p50    0.63 p99    1.97 max    2.74 ms  runs  1992.7/1k acks  cpu 0.584 s/1k acks  failed 0
quorum slow    w1 16384B think 20000us rtt 0.5ms  n    153       50 acks/s    0.83 MB/s p50    0.74 p99    2.53 max   31.77 ms  runs  1307.2/1k acks  cpu 0.392 s/1k acks  failed 0
quorum         w1 16384B think 20000us rtt 2.0ms  n    119       40 acks/s    0.65 MB/s p50    1.32 p99    7.09 max    7.40 ms  runs  1991.6/1k acks  cpu 0.588 s/1k acks  failed 0
quorum slow    w1 16384B think 20000us rtt 2.0ms  n    148       49 acks/s    0.81 MB/s p50    1.69 p99   11.24 max   12.27 ms  runs  1337.8/1k acks  cpu 0.473 s/1k acks  failed 0
async bound    w1 16384B think 20000us rtt 0      n    132       44 acks/s    0.71 MB/s p50    0.59 p99    2.18 max    2.24 ms  runs  2000.0/1k acks  cpu 0.682 s/1k acks  failed 0
s3 log         w1 16384B think 20000us put 20+20ms n     21        7 acks/s    0.11 MB/s p50  129.68 p99  138.92 max  138.92 ms  PUTs  1000.0/1k acks  cpu 0.000 s/1k acks  failed 0
s3 log         w1 16384B think 20000us put 20+80ms n     19        6 acks/s    0.10 MB/s p50  151.29 p99  189.47 max  189.47 ms  PUTs  1000.0/1k acks  cpu 0.000 s/1k acks  failed 0
quorum         w8 200B think 0us rtt 0.5ms        n  19773     6585 acks/s    1.32 MB/s p50    1.14 p99    2.90 max    5.48 ms  runs   359.2/1k acks  cpu 0.092 s/1k acks  failed 0
quorum slow    w8 200B think 0us rtt 0.5ms        n  15681     5225 acks/s    1.04 MB/s p50    1.37 p99    4.10 max   12.90 ms  runs   211.0/1k acks  cpu 0.085 s/1k acks  failed 0
quorum         w8 200B think 0us rtt 2.0ms        n   7588     2528 acks/s    0.51 MB/s p50    2.72 p99    9.59 max   14.15 ms  runs   327.4/1k acks  cpu 0.107 s/1k acks  failed 0
quorum slow    w8 200B think 0us rtt 2.0ms        n   5987     1994 acks/s    0.40 MB/s p50    3.29 p99   13.90 max   20.90 ms  runs   214.1/1k acks  cpu 0.109 s/1k acks  failed 0
async bound    w8 200B think 0us rtt 0            n  45409    15120 acks/s    3.02 MB/s p50    0.54 p99    0.98 max    5.04 ms  runs   432.9/1k acks  cpu 0.091 s/1k acks  failed 0
s3 log         w8 200B think 0us put 20+20ms      n    192       62 acks/s    0.01 MB/s p50  129.21 p99  139.55 max  139.61 ms  PUTs   125.0/1k acks  cpu 0.104 s/1k acks  failed 0
s3 log         w8 200B think 0us put 20+80ms      n    160       53 acks/s    0.01 MB/s p50  151.17 p99  189.39 max  189.41 ms  PUTs   125.0/1k acks  cpu 0.062 s/1k acks  failed 0
quorum         w8 200B think 20000us rtt 0.5ms    n   1152      371 acks/s    0.07 MB/s p50    0.62 p99    2.21 max    3.37 ms  runs  1861.1/1k acks  cpu 0.399 s/1k acks  failed 0
quorum slow    w8 200B think 20000us rtt 0.5ms    n   1162      382 acks/s    0.08 MB/s p50    0.78 p99    3.32 max    4.42 ms  runs  1005.2/1k acks  cpu 0.250 s/1k acks  failed 0
quorum         w8 200B think 20000us rtt 2.0ms    n   1049      344 acks/s    0.07 MB/s p50    2.12 p99    7.73 max   11.60 ms  runs  1463.3/1k acks  cpu 0.353 s/1k acks  failed 0
quorum slow    w8 200B think 20000us rtt 2.0ms    n   1004      327 acks/s    0.07 MB/s p50    3.15 p99   11.96 max   16.03 ms  runs   852.6/1k acks  cpu 0.289 s/1k acks  failed 0
async bound    w8 200B think 20000us rtt 0        n   1183      390 acks/s    0.08 MB/s p50    0.25 p99    2.27 max    5.30 ms  runs  1983.1/1k acks  cpu 0.321 s/1k acks  failed 0
s3 log         w8 200B think 20000us put 20+20ms  n    183       61 acks/s    0.01 MB/s p50  115.05 p99  138.34 max  138.82 ms  PUTs   125.7/1k acks  cpu 0.109 s/1k acks  failed 0
s3 log         w8 200B think 20000us put 20+80ms  n    159       52 acks/s    0.01 MB/s p50  131.96 p99  189.22 max  189.33 ms  PUTs   125.8/1k acks  cpu 0.126 s/1k acks  failed 0
quorum         w8 16384B think 0us rtt 0.5ms      n  15395     5127 acks/s   84.00 MB/s p50    1.45 p99    3.69 max   40.13 ms  runs   361.6/1k acks  cpu 0.142 s/1k acks  failed 0
quorum slow    w8 16384B think 0us rtt 0.5ms      n  13615     4535 acks/s   74.30 MB/s p50    1.58 p99    4.96 max    9.04 ms  runs   210.1/1k acks  cpu 0.130 s/1k acks  failed 0
quorum         w8 16384B think 0us rtt 2.0ms      n   7314     2437 acks/s   39.93 MB/s p50    2.91 p99    9.51 max   15.04 ms  runs   323.2/1k acks  cpu 0.148 s/1k acks  failed 0
quorum slow    w8 16384B think 0us rtt 2.0ms      n   5469     1819 acks/s   29.81 MB/s p50    3.82 p99   14.38 max   32.52 ms  runs   210.3/1k acks  cpu 0.166 s/1k acks  failed 0
async bound    w8 16384B think 0us rtt 0          n  20944     6977 acks/s  114.31 MB/s p50    0.96 p99    2.01 max  477.46 ms  runs   414.1/1k acks  cpu 0.149 s/1k acks  failed 0
s3 log         w8 16384B think 0us put 20+20ms    n    192       62 acks/s    1.02 MB/s p50  129.42 p99  138.99 max  139.04 ms  PUTs   125.0/1k acks  cpu 0.104 s/1k acks  failed 0
s3 log         w8 16384B think 0us put 20+80ms    n    160       53 acks/s    0.87 MB/s p50  151.24 p99  189.41 max  189.41 ms  PUTs   125.0/1k acks  cpu 0.062 s/1k acks  failed 0
quorum         w8 16384B think 20000us rtt 0.5ms  n   1181      388 acks/s    6.35 MB/s p50    0.72 p99    2.77 max    3.81 ms  runs  1826.4/1k acks  cpu 0.525 s/1k acks  failed 0
quorum slow    w8 16384B think 20000us rtt 0.5ms  n   1157      380 acks/s    6.22 MB/s p50    0.92 p99    3.79 max    4.76 ms  runs   984.4/1k acks  cpu 0.415 s/1k acks  failed 0
quorum         w8 16384B think 20000us rtt 2.0ms  n   1064      349 acks/s    5.71 MB/s p50    2.12 p99    9.03 max   11.39 ms  runs  1485.0/1k acks  cpu 0.414 s/1k acks  failed 0
quorum slow    w8 16384B think 20000us rtt 2.0ms  n    983      324 acks/s    5.31 MB/s p50    3.03 p99   20.08 max   49.83 ms  runs   832.1/1k acks  cpu 0.305 s/1k acks  failed 0
async bound    w8 16384B think 20000us rtt 0      n   1202      394 acks/s    6.46 MB/s p50    0.46 p99    1.79 max    6.47 ms  runs  1959.2/1k acks  cpu 0.549 s/1k acks  failed 0
s3 log         w8 16384B think 20000us put 20+20ms n    183       61 acks/s    0.99 MB/s p50  117.36 p99  138.63 max  139.00 ms  PUTs   125.7/1k acks  cpu 0.109 s/1k acks  failed 0
s3 log         w8 16384B think 20000us put 20+80ms n    164       53 acks/s    0.86 MB/s p50  128.57 p99  189.37 max  189.53 ms  PUTs   128.0/1k acks  cpu 0.122 s/1k acks  failed 0
quorum         w64 200B think 0us rtt 0.5ms       n  71857    23852 acks/s    4.77 MB/s p50    2.60 p99    5.43 max   13.05 ms  runs    51.8/1k acks  cpu 0.053 s/1k acks  failed 0
quorum slow    w64 200B think 0us rtt 0.5ms       n  71483    23745 acks/s    4.75 MB/s p50    2.55 p99    5.78 max   10.77 ms  runs    29.1/1k acks  cpu 0.042 s/1k acks  failed 0
quorum         w64 200B think 0us rtt 2.0ms       n  46784    15545 acks/s    3.11 MB/s p50    3.81 p99   10.02 max   17.81 ms  runs    45.1/1k acks  cpu 0.046 s/1k acks  failed 0
quorum slow    w64 200B think 0us rtt 2.0ms       n  37328    12397 acks/s    2.48 MB/s p50    4.53 p99   14.86 max   24.48 ms  runs    28.0/1k acks  cpu 0.045 s/1k acks  failed 0
async bound    w64 200B think 0us rtt 0           n 102058    33897 acks/s    6.78 MB/s p50    1.87 p99    3.68 max   12.27 ms  runs    70.0/1k acks  cpu 0.041 s/1k acks  failed 0
s3 log         w64 200B think 0us put 20+20ms     n   1536      494 acks/s    0.10 MB/s p50  129.92 p99  139.09 max  139.26 ms  PUTs    15.6/1k acks  cpu 0.033 s/1k acks  failed 0
s3 log         w64 200B think 0us put 20+80ms     n   1280      425 acks/s    0.08 MB/s p50  151.30 p99  189.89 max  191.23 ms  PUTs    15.6/1k acks  cpu 0.047 s/1k acks  failed 0
quorum         w64 200B think 20000us rtt 0.5ms   n   8908     2865 acks/s    0.57 MB/s p50    1.04 p99    3.53 max    9.89 ms  runs   747.4/1k acks  cpu 0.181 s/1k acks  failed 0
quorum slow    w64 200B think 20000us rtt 0.5ms   n   8823     2871 acks/s    0.57 MB/s p50    1.27 p99    4.28 max   17.37 ms  runs   388.9/1k acks  cpu 0.124 s/1k acks  failed 0
quorum         w64 200B think 20000us rtt 2.0ms   n   8207     2632 acks/s    0.53 MB/s p50    3.03 p99    9.27 max   14.39 ms  runs   302.2/1k acks  cpu 0.111 s/1k acks  failed 0
quorum slow    w64 200B think 20000us rtt 2.0ms   n   7829     2536 acks/s    0.51 MB/s p50    3.96 p99   13.84 max   17.94 ms  runs   159.8/1k acks  cpu 0.084 s/1k acks  failed 0
async bound    w64 200B think 20000us rtt 0       n   9389     3058 acks/s    0.61 MB/s p50    0.34 p99    2.00 max    3.98 ms  runs  1507.0/1k acks  cpu 0.255 s/1k acks  failed 0
s3 log         w64 200B think 20000us put 20+20ms n   1534      490 acks/s    0.10 MB/s p50  111.12 p99  137.02 max  139.14 ms  PUTs    16.3/1k acks  cpu 0.059 s/1k acks  failed 0
s3 log         w64 200B think 20000us put 20+80ms n   1522      488 acks/s    0.10 MB/s p50  105.09 p99  181.51 max  196.32 ms  PUTs    18.4/1k acks  cpu 0.059 s/1k acks  failed 0
quorum         w64 16384B think 0us rtt 0.5ms     n  39164    13007 acks/s  213.11 MB/s p50    4.45 p99   11.56 max  162.41 ms  runs    45.7/1k acks  cpu 0.095 s/1k acks  failed 0
quorum slow    w64 16384B think 0us rtt 0.5ms     n  36018    11971 acks/s  196.13 MB/s p50    4.17 p99   11.88 max  444.43 ms  runs    24.0/1k acks  cpu 0.087 s/1k acks  failed 0
quorum         w64 16384B think 0us rtt 2.0ms     n  26673     8853 acks/s  145.04 MB/s p50    5.49 p99   18.10 max  474.45 ms  runs    40.8/1k acks  cpu 0.094 s/1k acks  failed 0
quorum slow    w64 16384B think 0us rtt 2.0ms     n  23215     7694 acks/s  126.06 MB/s p50    6.46 p99   18.33 max  308.48 ms  runs    24.0/1k acks  cpu 0.100 s/1k acks  failed 0
async bound    w64 16384B think 0us rtt 0         n  33415    11096 acks/s  181.79 MB/s p50    4.01 p99   10.41 max  425.65 ms  runs    47.4/1k acks  cpu 0.092 s/1k acks  failed 0
s3 log         w64 16384B think 0us put 20+20ms   n   1472      489 acks/s    8.01 MB/s p50  131.01 p99  139.96 max  140.47 ms  PUTs    15.6/1k acks  cpu 0.082 s/1k acks  failed 0
s3 log         w64 16384B think 0us put 20+80ms   n   1280      420 acks/s    6.88 MB/s p50  152.34 p99  191.14 max  191.55 ms  PUTs    15.6/1k acks  cpu 0.086 s/1k acks  failed 0
quorum         w64 16384B think 20000us rtt 0.5ms n   8813     2838 acks/s   46.50 MB/s p50    1.30 p99    4.08 max   25.17 ms  runs   661.5/1k acks  cpu 0.235 s/1k acks  failed 0
quorum slow    w64 16384B think 20000us rtt 0.5ms n   8840     2823 acks/s   46.25 MB/s p50    1.66 p99    4.72 max    9.00 ms  runs   311.8/1k acks  cpu 0.218 s/1k acks  failed 0
quorum         w64 16384B think 20000us rtt 2.0ms n   7978     2573 acks/s   42.15 MB/s p50    3.31 p99    9.42 max   12.24 ms  runs   285.7/1k acks  cpu 0.175 s/1k acks  failed 0
quorum slow    w64 16384B think 20000us rtt 2.0ms n   7567     2427 acks/s   39.77 MB/s p50    4.61 p99   15.20 max   20.32 ms  runs   141.7/1k acks  cpu 0.156 s/1k acks  failed 0
async bound    w64 16384B think 20000us rtt 0     n   9190     3001 acks/s   49.17 MB/s p50    0.61 p99    3.34 max   16.73 ms  runs  1230.8/1k acks  cpu 0.286 s/1k acks  failed 0
s3 log         w64 16384B think 20000us put 20+20ms n   1617      519 acks/s    8.51 MB/s p50  105.37 p99  134.85 max  140.57 ms  PUTs    16.1/1k acks  cpu 0.074 s/1k acks  failed 0
s3 log         w64 16384B think 20000us put 20+80ms n   1459      469 acks/s    7.68 MB/s p50  115.00 p99  184.19 max  190.26 ms  PUTs    17.8/1k acks  cpu 0.075 s/1k acks  failed 0
```

## Measurement 2 at the spec's sizes, with register latency

Run on 2026-12-09, commit 4892192 plus this slice's harness changes, rustc 1.97.1, release build, `cargo test --release -p oss-writer --test it quorum_log::measure::takeover -- --ignored --nocapture` (defaults: sizes 151,680 and 1,516,800 records, 8 fill writers, 2 ms jittered round trip). Provisional sandbox numbers.

N is one minute of measurement 1's 8-writer throughput after the fix (2,528 acks/s at 2 ms, so 151,680 records) and ten times it. The harness reaches ten times by committing batches of 10 records rather than single ones (the fill takes about a minute at both sizes), so the larger run has about the same number of entries (30,000), each ten times larger: it scales bytes, not entries. The register stands behind S3-like waits (GET 10 ms + up to 5, PUT 20 ms + up to 20); the line's "register ... ms" is the sum of those waits over the take (in this run the waits as drawn; the harness now sums the time slept, which oversleeps by well under a millisecond a call).

| Records | Entries | Writer journal | Close: crash | zone lost | zone lost, one survivor slow | of which register | Replay (crash) | Total: quorum | S3 fence + replay | Peer bytes read |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 151,687 | 30,686 | 46.3 MB | 116 ms | 138 ms | 290 ms | 58 to 73 ms | 0.57 s | 0.63 to 0.79 s | 15.4 s | 184 MB |
| 1,516,860 | 29,936 | 398.9 MB | 262 ms | 213 ms | 348 ms | 59 to 77 ms | 2.85 s | 2.8 to 3.1 s | 16.5 s | 1,928 MB |

- **A minute of writes is taken over in under 0.8 s** in every case, against 15.4 s for the S3 log's fence and its 1,201 reads one after another. Ten times the bytes takes 2.8 to 3.1 s against 16.5 s.
- **The register is about half of a crash close** at the minute size: 3 reads and 1 conditional write, 58 to 77 ms of S3-like waits, against 116 to 262 ms of close. Seal and recovery are the rest, and the slow survivor's seal adds up to about 150 ms.
- **Replay grows with bytes** (0.57 s to 2.85 s for 8.6 times the journal), and peer bytes read stay about 4 times the journal: the 8 fill writers interleave the 4 shards through the whole span, so each shard's take reads most of it (as in the rerun above).
- Replayed records were checked equal to the logged ones in every quorum and S3 run, and no quorum run made an S3 request (both asserted).

```text
quorum crash             rtt 2.0ms              records   151687 entries   30686 (fill  61.4 s) close    115.6 ms replay    573.4 ms total    689.1 ms replayed   151687  register 3 reads 1 writes 57.5 ms, peer 41 reads 183.9 MB, writer journal 46.3 MB
quorum zone lost         rtt 2.0ms              records   151687 entries   30722 (fill  61.1 s) close    137.9 ms replay    488.9 ms total    626.8 ms replayed   151687  register 3 reads 1 writes 73.4 ms, peer 42 reads 184.0 MB, writer journal 46.3 MB
quorum zone lost, slow   rtt 2.0ms              records   151687 entries   30851 (fill  60.5 s) close    289.7 ms replay    501.2 ms total    790.9 ms replayed   151687  register 3 reads 1 writes 70.2 ms, peer 42 reads 184.0 MB, writer journal 46.3 MB
s3 fence                 put 20+20ms get 10+5ms records   151800 entries     600 (fill   0.1 s) close     63.1 ms replay  15334.7 ms total  15397.9 ms replayed   151800  S3 1 PUTs 1201 reads
quorum crash             rtt 2.0ms              records  1516860 entries   29936 (fill  61.5 s) close    261.6 ms replay   2851.5 ms total   3113.1 ms replayed  1516860  register 3 reads 1 writes 59.0 ms, peer 141 reads 1928.3 MB, writer journal 398.9 MB
quorum zone lost         rtt 2.0ms              records  1516850 entries   29918 (fill  62.2 s) close    212.7 ms replay   2584.3 ms total   2797.0 ms replayed  1516850  register 3 reads 1 writes 59.5 ms, peer 143 reads 1929.3 MB, writer journal 398.9 MB
quorum zone lost, slow   rtt 2.0ms              records  1516870 entries   30001 (fill  60.9 s) close    348.2 ms replay   2732.2 ms total   3080.4 ms replayed  1516870  register 3 reads 1 writes 76.8 ms, peer 143 reads 1928.8 MB, writer journal 398.9 MB
s3 fence                 put 20+20ms get 10+5ms records  1516800 entries     600 (fill   1.1 s) close     63.1 ms replay  16482.0 ms total  16545.1 ms replayed  1516800  S3 1 PUTs 1201 reads
```

## Measurement 3: recovery bytes

Run on 2026-12-09, same build, `cargo test --release -p oss-writer --test it quorum_log::measure::recovery -- --ignored --nocapture` (defaults: lags 0, 100 and 1,000 entries, base 1,000 entries, 2 ms jittered round trip). One writer commits one 200 B record at a time (one entry a commit, about 350 B with header and frame); once both peers hold the same last entry, one peer goes down and the writer logs K more entries on itself and the other; then the writer stops, its zone is lost, the lagging peer comes back, and a successor closes the epoch (seal quorum: both survivors). Recovered entries equal K in each run (asserted).

| K (lag) | `L` | LAC | Recovered as built | Entries in (LAC, `L`] (ADR 0901's bound) | Trim to `L` (no bound) | Close | of which register |
|---:|---:|---:|---:|---:|---:|---:|---:|
| 0 | 1,001 | 1,000 | 0 (0 KB) | 1 (0.4 KB) | 1,002 (348 KB) | 57 ms | 45 ms |
| 100 | 1,103 | 1,102 | 100 (35 KB) | 1 (0.4 KB) | 1,104 (384 KB) | 54 ms | 46 ms |
| 1,000 | 2,004 | 2,003 | 1,000 (351 KB) | 1 (0.4 KB) | 2,005 (700 KB) | 58 ms | 43 ms |

- **Recovery as built is bounded by lag, not by LAC.** Each lagging replica is filled from its own last entry to `L`, so it recovers K entries; the ADR's bound would recover only the entries above the last add confirmed, about one here (each run carries the previous ack's LAC). As built re-replicates more than ADR 0901 describes, up to `lag_entries` (4,096 by default, above which the writer drops a peer): at about 350 B an entry, at most about 1.4 MB a close for small records.
- **Recovering 1,000 entries costs no visible close time** (54 to 58 ms at every K): recovery reads the missing entries in a few large reads and writes them in runs of up to 256 entries, and the register's 1 read and 1 write (43 to 46 ms) are most of the close.
- **The trim-to-`L` figure is the whole epoch here:** nothing publishes in this rig, so the trim point stays at the epoch's start. In production it is the unpublished span.
- Cross-AZ: the recovered bytes cross twice (read from the holder, written to the lagging replica); the figures count them once. Measurement 4 counts both.

```text
recovery  lag     0  rtt 2.0ms  L   1001 LAC   1000 trim   0  as built     0 entries       0.0 KB  (LAC,L]     1 entries     0.4 KB  trim..L   1002 entries     348.4 KB  close   57.1 ms (register 1 reads 1 writes 44.7 ms)
recovery  lag   100  rtt 2.0ms  L   1103 LAC   1102 trim   0  as built   100 entries      35.1 KB  (LAC,L]     1 entries     0.4 KB  trim..L   1104 entries     384.2 KB  close   53.6 ms (register 1 reads 1 writes 45.7 ms)
recovery  lag  1000  rtt 2.0ms  L   2004 LAC   2003 trim   0  as built  1000 entries     351.0 KB  (LAC,L]     1 entries     0.4 KB  trim..L   2005 entries     700.4 KB  close   57.5 ms (register 1 reads 1 writes 43.1 ms)
```

## Measurement 4: cross-AZ bytes and the break-even

Run on 2026-12-09, commit b96dae4 plus this slice's harness, rustc 1.97.1, release build, `cargo test --release -p oss-writer --test it quorum_log::measure::bytes -- --ignored --nocapture` (3 s a load, peers at a 2 ms jittered round trip). Provisional sandbox numbers.

Each peer call the rig's link answers is also encoded as the node's transport client sends it: the transport's fixed and variable header with the signed MAC header (`x-serverless-transport-mac`, from the transport's own `Authenticator`), the action name and the message from `oss_transport::actions::quorum_log`; its answer as a response frame. Node ids and process ids are set as long as a deployment's (`writer-node-001/18f9c2a4b7e-1f3a`); the rig's own names are shorter. Not counted: TCP, IP and TLS overhead (assumption: TLS records add about 30 B for each 16 KiB, and TCP and IP headers about 52 B a packet); incarnation calls (one a peer an epoch), handshakes and pings; calls to a peer that is down or that refuse before reaching the replica (none in these runs' steady state). The encoding runs in the ack path; acks a second are within a few percent of measurement 1's rerun at most loads, lower with closed-loop 16 KiB records: 2,095 against 2,437 at 8 writers and 7,146 against 8,853 at 64.

**What one append carries besides its entries:** a 279 B request header and a 30 B answer, a peer.

| Writers | Record | Think | acks/s | Appends/s, both peers | Out B/ack | Back B/ack | Wire B a record B | Cross-AZ MB/s | Break-even, MB/s of records |
|---:|---:|---|---:|---:|---:|---:|---:|---:|---:|
| 1 | 200 B | 0 | 541 | 851 | 1,133 | 46 | 5.89 | 0.64 | 0.42 |
| 1 | 200 B | 20 ms | 46 | 91 | 1,239 | 56 | 6.47 | 0.06 | 0.39 |
| 1 | 16 KiB | 0 | 509 | 815 | 33,500 | 46 | 2.05 | 17.1 | 1.22 |
| 1 | 16 KiB | 20 ms | 39 | 78 | 33,603 | 55 | 2.05 | 1.32 | 1.22 |
| 8 | 200 B | 0 | 2,580 | 844 | 708 | 10 | 3.59 | 1.85 | 0.70 |
| 8 | 200 B | 20 ms | 355 | 523 | 1,084 | 42 | 5.63 | 0.40 | 0.44 |
| 8 | 16 KiB | 0 | 2,095 | 690 | 33,056 | 10 | 2.02 | 69.3 | 1.24 |
| 8 | 16 KiB | 20 ms | 357 | 529 | 33,458 | 43 | 2.04 | 11.9 | 1.22 |
| 64 | 200 B | 0 | 15,069 | 686 | 614 | 1 | 3.08 | 9.27 | 0.81 |
| 64 | 200 B | 20 ms | 2,561 | 762 | 695 | 9 | 3.52 | 1.80 | 0.71 |
| 64 | 16 KiB | 0 | 7,146 | 281 | 32,979 | 1 | 2.01 | 236 | 1.24 |
| 64 | 16 KiB | 20 ms | 2,463 | 644 | 33,050 | 8 | 2.02 | 81.4 | 1.24 |

- **Two peers make every record cross zones at least twice:** 2.0 wire bytes a record byte for 16 KiB records. Small records cost more: 3.1 to 6.5 bytes a record byte for 200 B records. Most of that is the node-log encoding of a record (its id, source and sequence numbers: about 300 B for a 200 B source, as the 64-writer rows show where appends carry many records). The rest is the 279 B header an append, shared by fewer records when appends are frequent and small.
- **The break-even is a byte rate per node**, because the S3 log's PUTs scale with windows and the quorum log's bytes with data: `PUTs/s saved x PUT price / (wire bytes a record byte x cross-AZ price a byte moved)` (the measured ratio counts both peers and both directions). Prices assumed (AWS us-east-1 list prices, read 2026-12-09): an S3 Standard PUT at $0.005 a thousand; data between zones at $0.01 a GB on each side, so $0.02 a GB moved. A busy node's S3 log makes 10 PUTs a second at its 100 ms window, $0.00005 a second. Below **0.4 to 0.8 MB/s of 200 B records, or about 1.2 MB/s of 16 KiB records, a node**, the quorum log's cross-AZ bytes cost less than the PUTs it saves. Above that it costs more, in proportion: at 64 closed-loop writers of 16 KiB records (236 MB/s cross-AZ) the transfer costs about 94 times the PUTs saved.
- That compares only these two line items. It leaves out the rest of an `ebs` index's cost (EBS volumes and their copies, AZ re-copy) and the S3 log's other requests. It decides nothing: `ebs` is an opt-in mode, chosen for latency rather than cost.
- **Takeover reads** (8 writers, 20,007 records, crash and zone lost): 24.1 to 24.2 MB back for 6.1 MB of journal, about 4 times, because the shards interleave (as in measurement 2). A seal is 248 B out and 51 B back; a read request 272 B. The read bytes cross zones once, from the replica to the successor, when the successor is in another zone.
- **Recovery** (lag 1,000, about 350 B entries): 0.355 MB read from the holder and 0.354 MB written to the lagging replica (4 runs). At most 0.71 MB crosses zones for the 351 KB recovered, twice the entry bytes; the read crosses only when the successor and the holder are in different zones.

```text
wire per append, besides its entries: request 279 B, answer 30 B
wire write w1 200B think 0us       541 acks/s      851 appends/s (1.57 a ack, both peers)  out   1132.6 B/ack back  45.5 B/ack     5.89 wire B a record B     0.64 MB/s cross-AZ  $/s quorum 1.27e-5 vs S3 PUTs saved 5.00e-5  break-even 0.42 MB/s of records  failed 0
wire write w1 200B think 20000us        46 acks/s       91 appends/s (1.99 a ack, both peers)  out   1238.9 B/ack back  56.0 B/ack     6.47 wire B a record B     0.06 MB/s cross-AZ  $/s quorum 1.18e-6 vs S3 PUTs saved 5.00e-5  break-even 0.39 MB/s of records  failed 0
wire write w1 16384B think 0us       509 acks/s      815 appends/s (1.60 a ack, both peers)  out  33499.8 B/ack back  46.3 B/ack     2.05 wire B a record B    17.07 MB/s cross-AZ  $/s quorum 3.41e-4 vs S3 PUTs saved 5.00e-5  break-even 1.22 MB/s of records  failed 0
wire write w1 16384B think 20000us        39 acks/s       78 appends/s (1.97 a ack, both peers)  out  33603.1 B/ack back  55.3 B/ack     2.05 wire B a record B     1.32 MB/s cross-AZ  $/s quorum 2.65e-5 vs S3 PUTs saved 5.00e-5  break-even 1.22 MB/s of records  failed 0
wire write w8 200B think 0us      2580 acks/s      844 appends/s (0.33 a ack, both peers)  out    707.8 B/ack back   9.5 B/ack     3.59 wire B a record B     1.85 MB/s cross-AZ  $/s quorum 3.70e-5 vs S3 PUTs saved 5.00e-5  break-even 0.70 MB/s of records  failed 0
wire write w8 200B think 20000us       355 acks/s      523 appends/s (1.47 a ack, both peers)  out   1083.8 B/ack back  42.5 B/ack     5.63 wire B a record B     0.40 MB/s cross-AZ  $/s quorum 8.00e-6 vs S3 PUTs saved 5.00e-5  break-even 0.44 MB/s of records  failed 0
wire write w8 16384B think 0us      2095 acks/s      690 appends/s (0.33 a ack, both peers)  out  33055.6 B/ack back   9.5 B/ack     2.02 wire B a record B    69.26 MB/s cross-AZ  $/s quorum 1.39e-3 vs S3 PUTs saved 5.00e-5  break-even 1.24 MB/s of records  failed 0
wire write w8 16384B think 20000us       357 acks/s      529 appends/s (1.48 a ack, both peers)  out  33457.5 B/ack back  42.8 B/ack     2.04 wire B a record B    11.95 MB/s cross-AZ  $/s quorum 2.39e-4 vs S3 PUTs saved 5.00e-5  break-even 1.22 MB/s of records  failed 0
wire write w64 200B think 0us     15069 acks/s      686 appends/s (0.05 a ack, both peers)  out    614.1 B/ack back   1.3 B/ack     3.08 wire B a record B     9.27 MB/s cross-AZ  $/s quorum 1.85e-4 vs S3 PUTs saved 5.00e-5  break-even 0.81 MB/s of records  failed 0
wire write w64 200B think 20000us      2561 acks/s      762 appends/s (0.30 a ack, both peers)  out    694.8 B/ack back   8.6 B/ack     3.52 wire B a record B     1.80 MB/s cross-AZ  $/s quorum 3.60e-5 vs S3 PUTs saved 5.00e-5  break-even 0.71 MB/s of records  failed 0
wire write w64 16384B think 0us      7146 acks/s      281 appends/s (0.04 a ack, both peers)  out  32978.9 B/ack back   1.1 B/ack     2.01 wire B a record B   235.68 MB/s cross-AZ  $/s quorum 4.71e-3 vs S3 PUTs saved 5.00e-5  break-even 1.24 MB/s of records  failed 0
wire write w64 16384B think 20000us      2463 acks/s      644 appends/s (0.26 a ack, both peers)  out  33050.3 B/ack back   7.5 B/ack     2.02 wire B a record B    81.43 MB/s cross-AZ  $/s quorum 1.63e-3 vs S3 PUTs saved 5.00e-5  break-even 1.24 MB/s of records  failed 0
quorum crash             rtt 2.0ms              records    20007 entries    4053 (fill   7.9 s) close     75.4 ms replay     93.2 ms total    168.6 ms replayed    20007  register 3 reads 1 writes 62.5 ms, peer 6 reads 24.1 MB, writer journal 6.1 MB
wire quorum crash             seal 3 calls 0.001 MB out 0.000 MB back (248 B out 51 B back a call), read 6 calls 0.002 MB out 24.141 MB back (272 B out 4023440 B back a call), recover 0 calls 0.000 MB out 0.000 MB back (0 B out 0 B back a call); total 24.143 MB, 3.99x the writer journal (6.1 MB)
quorum zone lost         rtt 2.0ms              records    20007 entries    4054 (fill   8.0 s) close     88.7 ms replay     95.1 ms total    183.7 ms replayed    20007  register 3 reads 1 writes 68.6 ms, peer 7 reads 24.1 MB, writer journal 6.1 MB
wire quorum zone lost         seal 2 calls 0.000 MB out 0.000 MB back (248 B out 51 B back a call), read 6 calls 0.002 MB out 24.180 MB back (272 B out 4030074 B back a call), recover 0 calls 0.000 MB out 0.000 MB back (0 B out 0 B back a call); total 24.183 MB, 3.99x the writer journal (6.1 MB)
wire recovery lag 1000        seal 2 calls 0.000 MB out 0.000 MB back (248 B out 51 B back a call), read 1 calls 0.000 MB out 0.355 MB back (273 B out 355045 B back a call), recover 4 calls 0.354 MB out 0.000 MB back (88524 B out 29 B back a call); total 0.710 MB
recovery  lag  1000  rtt 2.0ms  L   2001 LAC   2000 trim   0  as built  1000 entries     351.0 KB  (LAC,L]     1 entries     0.4 KB  trim..L   2002 entries     699.4 KB  close   62.4 ms (register 1 reads 1 writes 45.5 ms)
test quorum_log::measure::bytes::cross_az_bytes ... ok
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 646 filtered out; finished in 58.38s
```

## Measurement 5: replica fsyncs and IOPS

Run on 2026-12-09, same build, `cargo test --release -p oss-writer --test it quorum_log::measure::fsync -- --ignored --nocapture` (3 s a load). Three nodes in three zones each run a quorum committer at the load named, each a peer of the other two (peers at a 2 ms jittered round trip), each with one journal on the sandbox disk, all in one process. A group is one journal write and its fsync (the replica's group commit; a few more fsyncs come from other journal work, such as a new segment); a disk wrapper counts appended bytes, EBS operations and fsyncs. Each row is the mean of the three nodes: their groups a second agree within 4%; acks a second vary more at light loads (up to 17%, at about 45 acks/s). Each node's every group is checked fsynced, and no run made an S3 request (both asserted). Provisional: sandbox disk latency says nothing about EBS, so counts are reported, not latencies.

EBS I/O rule assumed: on an SSD volume (gp3, io2) an I/O of up to 256 KiB counts as one operation; each journal write is sequential and merged, so it counts as its bytes over 256 KiB, rounded up (counted write by write); its fsync counts as none. That is optimistic: the replica's fsync (`fdatasync`) after a write that grows the file also commits the file's size in the file system's journal, likely one more write a group, which would about double the IOPS of the small-record rows. Since 2026-12-10 the measurement counts through oss-quorum-log's `CountingDisk` ([cost meter](../ebs-cost-meter/SPEC.md)); its "EBS write IOPS" column is this same rule, and reads a second are printed beside it, which the rows below did not report.

| Window | Writers | Record | Think | acks/s a node | Groups/s a node | Entries a group | Journal MB/s a node | EBS IOPS a node |
|---:|---:|---:|---|---:|---:|---:|---:|---:|
| 0 | 1 | 200 B | 0 | 547 | 1,396 | 1.17 | 0.66 | 1,396 |
| 0 | 1 | 200 B | 20 ms | 47 | 139 | 1.01 | 0.06 | 139 |
| 0 | 1 | 16 KiB | 0 | 514 | 1,311 | 1.17 | 25.5 | 1,312 |
| 0 | 1 | 16 KiB | 20 ms | 46 | 136 | 1.01 | 2.28 | 136 |
| 0 | 8 | 200 B | 0 | 2,513 | 1,320 | 1.17 | 2.41 | 1,320 |
| 0 | 8 | 200 B | 20 ms | 347 | 825 | 1.11 | 0.40 | 825 |
| 0 | 8 | 16 KiB | 0 | 2,197 | 1,157 | 1.18 | 109 | 1,187 |
| 0 | 8 | 16 KiB | 20 ms | 341 | 794 | 1.11 | 17.0 | 794 |
| 0 | 64 | 200 B | 0 | 13,849 | 936 | 1.11 | 12.5 | 936 |
| 0 | 64 | 200 B | 20 ms | 2,606 | 1,215 | 1.17 | 2.47 | 1,215 |
| 0 | 64 | 16 KiB | 0 | 5,600 | 346 | 1.17 | 277 | 1,229 |
| 0 | 64 | 16 KiB | 20 ms | 2,491 | 1,013 | 1.17 | 123 | 1,095 |
| 250 us | 1 | 200 B | 0 | 473 | 1,243 | 1.14 | 0.57 | 1,243 |
| 250 us | 1 | 200 B | 20 ms | 45 | 135 | 1.00 | 0.05 | 135 |
| 250 us | 1 | 16 KiB | 0 | 437 | 1,147 | 1.14 | 21.8 | 1,147 |
| 250 us | 1 | 16 KiB | 20 ms | 48 | 141 | 1.01 | 2.37 | 141 |
| 250 us | 8 | 200 B | 0 | 3,555 | 1,176 | 1.14 | 3.33 | 1,176 |
| 250 us | 8 | 200 B | 20 ms | 342 | 755 | 1.10 | 0.39 | 755 |
| 250 us | 8 | 16 KiB | 0 | 2,565 | 879 | 1.14 | 127 | 969 |
| 250 us | 8 | 16 KiB | 20 ms | 339 | 760 | 1.10 | 16.8 | 760 |
| 250 us | 64 | 200 B | 0 | 14,602 | 947 | 1.12 | 13.2 | 947 |
| 250 us | 64 | 200 B | 20 ms | 2,642 | 1,245 | 1.16 | 2.50 | 1,245 |
| 250 us | 64 | 16 KiB | 0 | 5,048 | 303 | 1.15 | 250 | 1,090 |
| 250 us | 64 | 16 KiB | 20 ms | 2,170 | 913 | 1.17 | 107 | 986 |

- **Each replica takes three streams**, its own node's and two peers'. At light load each entry is its own group: one writer with 20 ms think time makes about 3 fsyncs a node for each ack (139 groups/s for 47 acks/s).
- **Groups hardly merge** (1.0 to 1.2 entries a group at every load and both windows). Each stream has at most one append in flight to a replica, so a group holds at most about three entries (one a stream), and here rarely more than one.
- **Under closed-loop load the round trip sets the group rate**, not the disk: up to about 1,400 groups a second a node (one closed-loop writer at window 0) is three streams of one append about every 2 ms (one round trip plus the fsync), and other closed-loop rows sit below it at 880 to 1,320. More writers put more records in each entry, not more groups. The 64-writer 16 KiB rows (about 300 to 350 groups a second, 250 to 280 MB/s of journal) are bound by bytes on the sandbox disk, which holds all three journals (about 800 MB/s together). How a slower fsync would change grouping was not measured.
- **IOPS** by the stated rule stay under 1,400 a node at every load here, within gp3's 3,000 baseline; with one more file-system write a group, the small-record closed-loop rows would come to about 2,800. Throughput is the bound for large records: 64 closed-loop writers of 16 KiB records write 250 to 280 MB/s of journal a node, past gp3's 125 MB/s baseline. Such a node would need provisioned throughput, or would run at the volume's rate.

```text
fsync n1 window 0us w1 200B think 0us      548 acks/s  groups    1391/s  entries  1.18 a group  journal    0.66 MB/s  fsyncs    1391/s  EBS IOPS    1391  failed 0
fsync n2 window 0us w1 200B think 0us      541 acks/s  groups    1397/s  entries  1.17 a group  journal    0.66 MB/s  fsyncs    1397/s  EBS IOPS    1397  failed 0
fsync n3 window 0us w1 200B think 0us      551 acks/s  groups    1399/s  entries  1.17 a group  journal    0.66 MB/s  fsyncs    1399/s  EBS IOPS    1399  failed 0
fsync n1 window 0us w1 200B think 20000us       46 acks/s  groups     137/s  entries  1.01 a group  journal    0.06 MB/s  fsyncs     137/s  EBS IOPS     137  failed 0
fsync n2 window 0us w1 200B think 20000us       46 acks/s  groups     139/s  entries  1.01 a group  journal    0.06 MB/s  fsyncs     139/s  EBS IOPS     139  failed 0
fsync n3 window 0us w1 200B think 20000us       48 acks/s  groups     140/s  entries  1.01 a group  journal    0.06 MB/s  fsyncs     140/s  EBS IOPS     140  failed 0
fsync n1 window 0us w1 16384B think 0us      516 acks/s  groups    1318/s  entries  1.17 a group  journal   25.55 MB/s  fsyncs    1318/s  EBS IOPS    1318  failed 0
fsync n2 window 0us w1 16384B think 0us      510 acks/s  groups    1313/s  entries  1.17 a group  journal   25.56 MB/s  fsyncs    1314/s  EBS IOPS    1314  failed 0
fsync n3 window 0us w1 16384B think 0us      515 acks/s  groups    1303/s  entries  1.18 a group  journal   25.53 MB/s  fsyncs    1304/s  EBS IOPS    1304  failed 0
fsync n1 window 0us w1 16384B think 20000us       46 acks/s  groups     136/s  entries  1.01 a group  journal    2.27 MB/s  fsyncs     136/s  EBS IOPS     136  failed 0
fsync n2 window 0us w1 16384B think 20000us       47 acks/s  groups     135/s  entries  1.01 a group  journal    2.27 MB/s  fsyncs     135/s  EBS IOPS     135  failed 0
fsync n3 window 0us w1 16384B think 20000us       44 acks/s  groups     136/s  entries  1.01 a group  journal    2.29 MB/s  fsyncs     136/s  EBS IOPS     136  failed 0
fsync n1 window 0us w8 200B think 0us     2618 acks/s  groups    1322/s  entries  1.17 a group  journal    2.41 MB/s  fsyncs    1322/s  EBS IOPS    1322  failed 0
fsync n2 window 0us w8 200B think 0us     2491 acks/s  groups    1322/s  entries  1.17 a group  journal    2.41 MB/s  fsyncs    1322/s  EBS IOPS    1322  failed 0
fsync n3 window 0us w8 200B think 0us     2430 acks/s  groups    1315/s  entries  1.17 a group  journal    2.41 MB/s  fsyncs    1315/s  EBS IOPS    1315  failed 0
fsync n1 window 0us w8 200B think 20000us      359 acks/s  groups     821/s  entries  1.12 a group  journal    0.40 MB/s  fsyncs     821/s  EBS IOPS     821  failed 0
fsync n2 window 0us w8 200B think 20000us      345 acks/s  groups     833/s  entries  1.09 a group  journal    0.40 MB/s  fsyncs     833/s  EBS IOPS     833  failed 0
fsync n3 window 0us w8 200B think 20000us      338 acks/s  groups     821/s  entries  1.11 a group  journal    0.40 MB/s  fsyncs     821/s  EBS IOPS     821  failed 0
fsync n1 window 0us w8 16384B think 0us     2204 acks/s  groups    1157/s  entries  1.18 a group  journal  108.65 MB/s  fsyncs    1158/s  EBS IOPS    1186  failed 0
fsync n2 window 0us w8 16384B think 0us     2230 acks/s  groups    1149/s  entries  1.18 a group  journal  108.78 MB/s  fsyncs    1151/s  EBS IOPS    1180  failed 0
fsync n3 window 0us w8 16384B think 0us     2158 acks/s  groups    1166/s  entries  1.17 a group  journal  108.75 MB/s  fsyncs    1167/s  EBS IOPS    1196  failed 0
fsync n1 window 0us w8 16384B think 20000us      337 acks/s  groups     790/s  entries  1.11 a group  journal   16.87 MB/s  fsyncs     790/s  EBS IOPS     790  failed 0
fsync n2 window 0us w8 16384B think 20000us      337 acks/s  groups     801/s  entries  1.11 a group  journal   17.06 MB/s  fsyncs     801/s  EBS IOPS     801  failed 0
fsync n3 window 0us w8 16384B think 20000us      349 acks/s  groups     792/s  entries  1.11 a group  journal   16.95 MB/s  fsyncs     792/s  EBS IOPS     792  failed 0
fsync n1 window 0us w64 200B think 0us    13673 acks/s  groups     935/s  entries  1.11 a group  journal   12.54 MB/s  fsyncs     935/s  EBS IOPS     935  failed 0
fsync n2 window 0us w64 200B think 0us    14060 acks/s  groups     933/s  entries  1.11 a group  journal   12.54 MB/s  fsyncs     933/s  EBS IOPS     933  failed 0
fsync n3 window 0us w64 200B think 0us    13814 acks/s  groups     939/s  entries  1.11 a group  journal   12.56 MB/s  fsyncs     939/s  EBS IOPS     939  failed 0
fsync n1 window 0us w64 200B think 20000us     2611 acks/s  groups    1225/s  entries  1.16 a group  journal    2.48 MB/s  fsyncs    1225/s  EBS IOPS    1225  failed 0
fsync n2 window 0us w64 200B think 20000us     2599 acks/s  groups    1189/s  entries  1.19 a group  journal    2.46 MB/s  fsyncs    1189/s  EBS IOPS    1189  failed 0
fsync n3 window 0us w64 200B think 20000us     2609 acks/s  groups    1232/s  entries  1.15 a group  journal    2.47 MB/s  fsyncs    1232/s  EBS IOPS    1232  failed 0
fsync n1 window 0us w64 16384B think 0us     5599 acks/s  groups     343/s  entries  1.18 a group  journal  276.82 MB/s  fsyncs     347/s  EBS IOPS    1229  failed 0
fsync n2 window 0us w64 16384B think 0us     5647 acks/s  groups     349/s  entries  1.16 a group  journal  276.99 MB/s  fsyncs     353/s  EBS IOPS    1231  failed 0
fsync n3 window 0us w64 16384B think 0us     5553 acks/s  groups     347/s  entries  1.16 a group  journal  276.63 MB/s  fsyncs     351/s  EBS IOPS    1228  failed 0
fsync n1 window 0us w64 16384B think 20000us     2481 acks/s  groups    1015/s  entries  1.18 a group  journal  124.01 MB/s  fsyncs    1016/s  EBS IOPS    1100  failed 0
fsync n2 window 0us w64 16384B think 20000us     2492 acks/s  groups    1020/s  entries  1.16 a group  journal  123.02 MB/s  fsyncs    1022/s  EBS IOPS    1100  failed 0
fsync n3 window 0us w64 16384B think 20000us     2499 acks/s  groups    1005/s  entries  1.18 a group  journal  122.78 MB/s  fsyncs    1006/s  EBS IOPS    1085  failed 0
fsync n1 window 250us w1 200B think 0us      473 acks/s  groups    1243/s  entries  1.14 a group  journal    0.57 MB/s  fsyncs    1243/s  EBS IOPS    1243  failed 0
fsync n2 window 250us w1 200B think 0us      479 acks/s  groups    1239/s  entries  1.15 a group  journal    0.57 MB/s  fsyncs    1238/s  EBS IOPS    1238  failed 0
fsync n3 window 250us w1 200B think 0us      468 acks/s  groups    1247/s  entries  1.14 a group  journal    0.57 MB/s  fsyncs    1247/s  EBS IOPS    1247  failed 0
fsync n1 window 250us w1 200B think 20000us       47 acks/s  groups     135/s  entries  1.00 a group  journal    0.05 MB/s  fsyncs     135/s  EBS IOPS     135  failed 0
fsync n2 window 250us w1 200B think 20000us       43 acks/s  groups     134/s  entries  1.01 a group  journal    0.05 MB/s  fsyncs     134/s  EBS IOPS     134  failed 0
fsync n3 window 250us w1 200B think 20000us       46 acks/s  groups     135/s  entries  1.00 a group  journal    0.05 MB/s  fsyncs     135/s  EBS IOPS     135  failed 0
fsync n1 window 250us w1 16384B think 0us      434 acks/s  groups    1142/s  entries  1.15 a group  journal   21.74 MB/s  fsyncs    1142/s  EBS IOPS    1142  failed 0
fsync n2 window 250us w1 16384B think 0us      437 acks/s  groups    1136/s  entries  1.15 a group  journal   21.76 MB/s  fsyncs    1136/s  EBS IOPS    1136  failed 0
fsync n3 window 250us w1 16384B think 0us      441 acks/s  groups    1162/s  entries  1.13 a group  journal   21.75 MB/s  fsyncs    1162/s  EBS IOPS    1162  failed 0
fsync n1 window 250us w1 16384B think 20000us       43 acks/s  groups     142/s  entries  1.01 a group  journal    2.37 MB/s  fsyncs     142/s  EBS IOPS     142  failed 0
fsync n2 window 250us w1 16384B think 20000us       51 acks/s  groups     142/s  entries  1.01 a group  journal    2.38 MB/s  fsyncs     142/s  EBS IOPS     142  failed 0
fsync n3 window 250us w1 16384B think 20000us       49 acks/s  groups     140/s  entries  1.02 a group  journal    2.36 MB/s  fsyncs     140/s  EBS IOPS     140  failed 0
fsync n1 window 250us w8 200B think 0us     3641 acks/s  groups    1179/s  entries  1.14 a group  journal    3.33 MB/s  fsyncs    1179/s  EBS IOPS    1179  failed 0
fsync n2 window 250us w8 200B think 0us     3595 acks/s  groups    1177/s  entries  1.14 a group  journal    3.33 MB/s  fsyncs    1177/s  EBS IOPS    1177  failed 0
fsync n3 window 250us w8 200B think 0us     3430 acks/s  groups    1172/s  entries  1.15 a group  journal    3.33 MB/s  fsyncs    1172/s  EBS IOPS    1172  failed 0
fsync n1 window 250us w8 200B think 20000us      342 acks/s  groups     767/s  entries  1.09 a group  journal    0.39 MB/s  fsyncs     767/s  EBS IOPS     767  failed 0
fsync n2 window 250us w8 200B think 20000us      338 acks/s  groups     750/s  entries  1.10 a group  journal    0.39 MB/s  fsyncs     750/s  EBS IOPS     750  failed 0
fsync n3 window 250us w8 200B think 20000us      347 acks/s  groups     747/s  entries  1.11 a group  journal    0.39 MB/s  fsyncs     747/s  EBS IOPS     747  failed 0
test quorum_log::measure::fsync::symmetric_three_node_fsyncs has been running for over 60 seconds
fsync n1 window 250us w8 16384B think 0us     2579 acks/s  groups     881/s  entries  1.14 a group  journal  126.97 MB/s  fsyncs     883/s  EBS IOPS     968  failed 0
fsync n2 window 250us w8 16384B think 0us     2569 acks/s  groups     862/s  entries  1.16 a group  journal  126.91 MB/s  fsyncs     864/s  EBS IOPS     962  failed 0
fsync n3 window 250us w8 16384B think 0us     2548 acks/s  groups     894/s  entries  1.12 a group  journal  126.97 MB/s  fsyncs     896/s  EBS IOPS     977  failed 0
fsync n1 window 250us w8 16384B think 20000us      339 acks/s  groups     770/s  entries  1.08 a group  journal   16.82 MB/s  fsyncs     770/s  EBS IOPS     770  failed 0
fsync n2 window 250us w8 16384B think 20000us      338 acks/s  groups     756/s  entries  1.11 a group  journal   16.88 MB/s  fsyncs     756/s  EBS IOPS     756  failed 0
fsync n3 window 250us w8 16384B think 20000us      340 acks/s  groups     753/s  entries  1.11 a group  journal   16.84 MB/s  fsyncs     753/s  EBS IOPS     753  failed 0
fsync n1 window 250us w64 200B think 0us    14582 acks/s  groups     937/s  entries  1.13 a group  journal   13.22 MB/s  fsyncs     937/s  EBS IOPS     937  failed 0
fsync n2 window 250us w64 200B think 0us    14582 acks/s  groups     959/s  entries  1.10 a group  journal   13.23 MB/s  fsyncs     959/s  EBS IOPS     959  failed 0
fsync n3 window 250us w64 200B think 0us    14643 acks/s  groups     946/s  entries  1.12 a group  journal   13.22 MB/s  fsyncs     946/s  EBS IOPS     946  failed 0
fsync n1 window 250us w64 200B think 20000us     2590 acks/s  groups    1249/s  entries  1.16 a group  journal    2.50 MB/s  fsyncs    1249/s  EBS IOPS    1249  failed 0
fsync n2 window 250us w64 200B think 20000us     2674 acks/s  groups    1241/s  entries  1.16 a group  journal    2.50 MB/s  fsyncs    1241/s  EBS IOPS    1241  failed 0
fsync n3 window 250us w64 200B think 20000us     2663 acks/s  groups    1245/s  entries  1.17 a group  journal    2.51 MB/s  fsyncs    1245/s  EBS IOPS    1245  failed 0
fsync n1 window 250us w64 16384B think 0us     4945 acks/s  groups     298/s  entries  1.18 a group  journal  249.59 MB/s  fsyncs     301/s  EBS IOPS    1088  failed 0
fsync n2 window 250us w64 16384B think 0us     5035 acks/s  groups     308/s  entries  1.13 a group  journal  249.56 MB/s  fsyncs     312/s  EBS IOPS    1093  failed 0
fsync n3 window 250us w64 16384B think 0us     5165 acks/s  groups     303/s  entries  1.15 a group  journal  249.70 MB/s  fsyncs     307/s  EBS IOPS    1090  failed 0
fsync n1 window 250us w64 16384B think 20000us     2170 acks/s  groups     914/s  entries  1.17 a group  journal  107.42 MB/s  fsyncs     916/s  EBS IOPS     986  failed 0
fsync n2 window 250us w64 16384B think 20000us     2163 acks/s  groups     913/s  entries  1.17 a group  journal  107.35 MB/s  fsyncs     914/s  EBS IOPS     987  failed 0
fsync n3 window 250us w64 16384B think 20000us     2176 acks/s  groups     911/s  entries  1.17 a group  journal  107.37 MB/s  fsyncs     912/s  EBS IOPS     985  failed 0
test quorum_log::measure::fsync::symmetric_three_node_fsyncs ... ok
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 646 filtered out; finished in 79.59s
```

## Not covered by this slice

Needed before the `ebs` 501 lifts, and not measured here: ADR 0900's other conditions (a cross-AZ `StateStore`, copies and repair, meter cost classes); ADR 0901's model check or deterministic simulation; ensemble change (writes stall while a peer is down); a throughput ceiling and the memory peak under load; refresh lag; AZ re-copy.
