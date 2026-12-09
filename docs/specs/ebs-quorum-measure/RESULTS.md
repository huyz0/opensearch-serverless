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

## Measurements 2 to 5

Not yet run: takeover, register latency and recovery (sub-slice 5b), cross-AZ bytes and replica fsync (5c).

## Not covered by this slice

Needed before the `ebs` 501 lifts, and not measured here: ADR 0900's other conditions (a cross-AZ `StateStore`, copies and repair, meter cost classes); ADR 0901's model check or deterministic simulation; ensemble change (writes stall while a peer is down); a throughput ceiling and the memory peak under load; refresh lag; AZ re-copy.
