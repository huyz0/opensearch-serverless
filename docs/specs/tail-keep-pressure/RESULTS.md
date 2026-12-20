# Results: the tail keep under pressure, with the switch off and on

Provisional: emulator numbers from one sandbox, all three nodes in one process. They compare cells run the same way; they are not absolute.

## How it was run

First run (the earlier form of the rig; the second run's changes are listed in its section): `REFRESH_GATE_MEASURE_SECS=90` set, then `cargo test --release -p oss-node --all-features --test tail_keep_pressure_measure -- --ignored --nocapture` (crates/node/tests/tail_keep_pressure_measure.rs, cells shared with ebs-refresh-gate's measurement in crates/node/tests/refresh_gate_rig/cells.rs), on 2026-12-09:

- A fresh fleet per cell: three nodes (n1 and n3 in az1, n2 in az2) on the S3 emulator behind its HTTP front end, with the Java shell's latency profile (GET 20 to 30 ms, PUT 40 to 60 ms). Two copies in two zones, visibility `everywhere`, the default 60 s checkpoint age, and the cell's gate mode and pressure switch put in the register before the nodes start.
- One shard, `refresh_interval` 1s. The client asks for 1,000 documents of about 200 B a second, in bulks of 10 from 100 threads, through the owner node. It is closed-loop and acknowledged about 530 a second in every cell, so all cells ran at the same rate.
- With client refreshes, one `POST /{index}/_refresh` a second goes through the owner.
- A probe on the non-owner node times each acknowledged write until `_count` covers it (every 250 ms; it gives up after 30 s). "Reader refused" counts the `_count` answers that were not 200.
- "Slow holder" is `indices.replication.max_bytes_per_sec` at 256kb.
- Write latency is each bulk's time until it was answered.
- Requests are every GET or ranged GET, and every PUT, the emulator served during the cell, divided by its seconds.

## Table

| gate | pressure | client refreshes | docs/s | acked/s | write p50 / p99 ms | refresh failed | fell back / refreshes | pressure flushes / publishes | visible p50 / p99 ms | reader refused | dropped | kept max records | GETs / PUTs a second |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| off | off | 1/s | 1000 | 531 | 298 / 4480 | 0 | 2/90 | 0 / 0 | 95 / 19333 | 109 | 450 | 20000 | 40.9 / 8.7 |
| off | on | 1/s | 1000 | 531 | 321 / 4509 | 0 | 0/90 | 3 / 0 | 94 / 9566 | 85 | 0 | 15120 | 38.8 / 8.7 |
| enforce | off | 1/s | 1000 | 530 | 365 / 4485 | 0 | 2/90 | 0 / 0 | 91 / 19335 | 110 | 630 | 20000 | 13.7 / 8.6 |
| enforce | on | 1/s | 1000 | 531 | 318 / 4572 | 0 | 0/90 | 3 / 0 | 100 / 9595 | 86 | 0 | 15120 | 11.8 / 8.6 |
| enforce | off | 1/s | 1000 (holder 256kb/s) | 528 | 311 / 4354 | 0 | 2/88 | 0 / 0 | 85 / 21139 | 132 | 3220 | 20000 | 15.7 / 8.6 |
| enforce | on | 1/s | 1000 (holder 256kb/s) | 531 | 353 / 4424 | 0 | 0/90 | 3 / 0 | 97 / 11869 | 99 | 0 | 16720 | 13.4 / 8.6 |
| off | off | none | 1000 | 530 | 311 / 4464 | 0 | 0/0 | 0 / 0 | 94 / 226 | 165 | 12910 | 20000 | 45.5 / 8.6 |
| off | on | none | 1000 | 530 | 386 / 4566 | 0 | 0/0 | 3 / 0 | 90 / 281 | 30 | 0 | 15120 | 33.6 / 8.6 |

## Reading

- **Drops.** With the switch off, every cell dropped records from the keep, from 450 (gate off) to 12,910 (no client refreshes). With it on, every cell dropped none; the most kept was 15,120 records (16,720 with the slow holder), where 15,000 is three quarters of the 20,000-record bound. Each on-cell made 3 pressure flushes in 90 s and no full publish, so the full-publish path was not exercised.
- **Fallback publishes.** With client refreshes and the switch off, 2 refreshes in 88 to 90 fell back to a synchronous publish. With it on, none did.
- **Visibility.** Median visibility was the same off and on (85 to 100 ms). In the three cells with client refreshes the p99 fell (19.3 to 9.6 s, 19.3 to 9.6 s, 21.1 to 11.9 s) and the reader refused fewer counts. Those cells still show a p99 of 9.6 to 11.9 s with nothing dropped; that is not explained and not claimed fixed (P4). Without client refreshes the p99 rose from 226 to 281 ms, which fails P5's visibility condition as written. The probe times one sample at a time, so a long stall yields one sample: every p99 here rests on few samples, and the sample counts were not recorded.
- **Writes.** Write p99 rose in all four pairs, by 0.6% to 2.3% (4,480 to 4,509; 4,485 to 4,572; 4,354 to 4,424; 4,464 to 4,566 ms). Each cell ran once, so the run-to-run spread is unknown. Write p50 moved both ways (+8%, -13%, +14%, +24%). The cause of the multi-second write p99 in every cell is not known.
- **Requests.** PUTs a second read the same off and on at one decimal (8.7, 8.6, 8.6, 8.6). The switch's three register writes in 90 s (0.03 a second) are below that precision, so these rows cannot show whether PUTs rose. GETs a second were lower with the switch on in every pair (40.9 to 38.8, 13.7 to 11.8, 15.7 to 13.4, 45.5 to 33.6); the rig does not split GETs by caller, so the cause is not known.

## Decision

Two independent reviews (2026-12-09), given the spec, the table and the code, both chose to keep the switch off and measure more (no tie-break). Of P5's conditions, drops fell; visible p99 regressed in the no-refresh cell; write p99 rose slightly in every pair with the spread unknown; PUTs a second are not resolvable at this precision, and the full-publish path never ran. Before the default is decided again: repeat the off/on pairs (the no-refresh pair at least three times each), record raw PUT counts split by kind, record the visibility probe's sample and give-up counts, and add cells that take the full-publish path (no staged commit, large records) and node pressure (many shards near the byte bound). The default stays false.

## Second run

Run on 2026-12-09 and 2026-12-10, as the first decision asked: `REFRESH_GATE_MEASURE_SECS=90` and `REFRESH_GATE_MEASURE_REPEAT=3` set, then the same command. Six pairs, each run three times, off and on alternating which goes first. Changes from the first run, from the rig's review:

- Write latency is timed from when a bulk was due, so a stalled client is not hidden. "Bulks failed" counts the bulks not acknowledged; nearly all are 429 "object store slow to take writes" (appends of about 5 s in the closed-loop rig).
- Register writes are the commit register's generation delta; PUTs are the raw count over the cell.
- The visibility probe's samples, those it gave up on after 30 s, and those cut by the cell's end, are counted. "Samples refused" counts samples with a refused `_count` answer.
- Two new pairs take paths the first run never did: `refresh_interval` -1 with 2,000 B documents (no staged commit, so pressure takes the full-publish path: 7 pressure publishes a run), and `1s` with 2,000 B documents (byte pressure, relieved by flushing staged commits).
- The sandbox restarted during the first attempt at the fifth pair; the fifth and sixth pairs were rerun in full, and only that rerun is shown.

| gate | pressure | client refreshes | refresh interval | doc | run | acked/s | write p50 / p99 ms from due | bulks failed | fell back / failed / refreshes | pressure flushes / publishes | register writes | visible p50 / p99 ms | visible samples / gave up / cut | samples refused | dropped | kept max records | short/busy | GETs / PUTs a second | PUTs |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| off | off | 1/s | 1s | 200 B | 0 | 530 | 1551 / 8060 | 4201 | 2/0/90 | 0 / 0 | 2 | 98 / 19052 | 180 / 0 / 0 | 2 | 460 | 20000 | - | 40.32 / 8.65 | 795 |
| off | on | 1/s | 1s | 200 B | 0 | 532 | 1674 / 8516 | 3918 | 0/0/90 | 3 / 0 | 3 | 104 / 9607 | 212 / 0 / 0 | 3 | 0 | 15000 | - | 39.17 / 8.66 | 795 |
| off | on | 1/s | 1s | 200 B | 1 | 532 | 1604 / 8044 | 4154 | 0/0/90 | 3 / 0 | 3 | 94 / 9488 | 214 / 0 / 0 | 3 | 0 | 15120 | - | 38.73 / 8.66 | 795 |
| off | off | 1/s | 1s | 200 B | 1 | 525 | 1585 / 7234 | 4034 | 2/0/90 | 0 / 0 | 2 | 84 / 20021 | 174 / 0 / 0 | 2 | 1140 | 20000 | - | 41.37 / 8.63 | 792 |
| off | off | 1/s | 1s | 200 B | 2 | 530 | 1628 / 7680 | 3970 | 2/0/90 | 0 / 0 | 2 | 106 / 19163 | 178 / 0 / 0 | 2 | 370 | 20000 | - | 40.81 / 8.63 | 789 |
| off | on | 1/s | 1s | 200 B | 2 | 531 | 1639 / 7310 | 3983 | 0/0/90 | 3 / 0 | 3 | 109 / 9511 | 210 / 0 / 0 | 3 | 0 | 15040 | - | 38.15 / 8.65 | 795 |
| enforce | off | 1/s | 1s | 200 B | 0 | 530 | 1566 / 6728 | 3972 | 2/0/90 | 0 / 0 | 2 | 94 / 19303 | 177 / 0 / 0 | 2 | 820 | 20000 | 0/0 | 13.58 / 8.65 | 790 |
| enforce | on | 1/s | 1s | 200 B | 0 | 528 | 1527 / 7345 | 4197 | 0/0/90 | 3 / 0 | 3 | 105 / 9257 | 210 / 0 / 0 | 3 | 0 | 15010 | 0/0 | 11.48 / 8.63 | 793 |
| enforce | on | 1/s | 1s | 200 B | 1 | 531 | 1577 / 7056 | 4014 | 0/0/90 | 3 / 0 | 3 | 92 / 9663 | 212 / 0 / 0 | 3 | 0 | 15040 | 0/0 | 11.35 / 8.64 | 794 |
| enforce | off | 1/s | 1s | 200 B | 1 | 529 | 1600 / 6489 | 4072 | 2/0/90 | 0 / 0 | 2 | 96 / 19379 | 177 / 0 / 0 | 2 | 660 | 20000 | 0/0 | 13.77 / 8.60 | 783 |
| enforce | off | 1/s | 1s | 200 B | 2 | 528 | 1526 / 7167 | 4073 | 2/0/90 | 0 / 0 | 2 | 93 / 19346 | 173 / 0 / 0 | 2 | 1060 | 20000 | 0/0 | 14.10 / 8.63 | 792 |
| enforce | on | 1/s | 1s | 200 B | 2 | 530 | 1579 / 7377 | 4051 | 0/0/90 | 3 / 0 | 3 | 99 / 9611 | 210 / 0 / 0 | 3 | 0 | 15140 | 0/0 | 11.68 / 8.64 | 793 |
| enforce (holder 256kb/s) | off | 1/s | 1s | 200 B | 0 | 528 | 1482 / 7179 | 4053 | 2/0/88 | 0 / 0 | 2 | 100 / 21103 | 158 / 0 / 0 | 2 | 3200 | 20000 | 0/0 | 15.09 / 8.61 | 789 |
| enforce (holder 256kb/s) | on | 1/s | 1s | 200 B | 0 | 531 | 1571 / 6782 | 4152 | 0/0/90 | 3 / 0 | 3 | 107 / 11479 | 186 / 0 / 0 | 3 | 0 | 16760 | 0/0 | 13.05 / 8.60 | 790 |
| enforce (holder 256kb/s) | on | 1/s | 1s | 200 B | 1 | 532 | 1621 / 7523 | 4097 | 0/0/90 | 3 / 0 | 3 | 93 / 11547 | 191 / 0 / 0 | 3 | 0 | 16880 | 0/0 | 13.54 / 8.62 | 791 |
| enforce (holder 256kb/s) | off | 1/s | 1s | 200 B | 1 | 530 | 1557 / 6453 | 3975 | 2/0/88 | 0 / 0 | 2 | 99 / 20467 | 164 / 0 / 0 | 2 | 2820 | 20000 | 0/0 | 15.22 / 8.63 | 792 |
| enforce (holder 256kb/s) | off | 1/s | 1s | 200 B | 2 | 530 | 1595 / 7494 | 3980 | 2/0/87 | 0 / 0 | 2 | 107 / 21455 | 158 / 0 / 0 | 2 | 3460 | 20000 | 0/0 | 16.31 / 8.56 | 781 |
| enforce (holder 256kb/s) | on | 1/s | 1s | 200 B | 2 | 533 | 1743 / 7535 | 3957 | 0/0/90 | 3 / 0 | 3 | 101 / 11586 | 190 / 0 / 0 | 3 | 0 | 16640 | 0/0 | 13.80 / 8.63 | 791 |
| off | off | none | 1s | 200 B | 0 | 530 | 1608 / 7210 | 3851 | 0/0/0 | 0 / 0 | 1 | 89 / 231 | 131 / 1 / 1 | 2 | 12570 | 20000 | - | 42.14 / 8.62 | 789 |
| off | on | none | 1s | 200 B | 0 | 530 | 1731 / 9141 | 4180 | 0/0/0 | 3 / 0 | 3 | 92 / 225 | 130 / 1 / 1 | 1 | 0 | 15110 | - | 33.75 / 8.65 | 795 |
| off | on | none | 1s | 200 B | 1 | 531 | 1572 / 6791 | 3929 | 0/0/0 | 3 / 0 | 3 | 100 / 292 | 130 / 1 / 1 | 1 | 0 | 15110 | - | 33.90 / 8.64 | 790 |
| off | off | none | 1s | 200 B | 1 | 529 | 1648 / 8171 | 4105 | 0/0/0 | 0 / 0 | 1 | 100 / 281 | 130 / 1 / 1 | 2 | 12540 | 20000 | - | 41.47 / 8.64 | 789 |
| off | off | none | 1s | 200 B | 2 | 532 | 1732 / 8012 | 4020 | 0/0/0 | 0 / 0 | 1 | 106 / 281 | 130 / 1 / 1 | 2 | 12920 | 20000 | - | 45.94 / 8.64 | 794 |
| off | on | none | 1s | 200 B | 2 | 533 | 1702 / 8467 | 4084 | 0/0/0 | 3 / 0 | 3 | 90 / 260 | 125 / 1 / 1 | 1 | 0 | 15040 | - | 33.56 / 8.67 | 792 |
| off | off | none | -1 | 2000 B | 0 | 526 | 1489 / 7088 | 3975 | 0/0/0 | 0 / 0 | 1 | 161 / 2511 | 68 / 2 / 0 | 3 | 33560 | 8288 | - | 55.58 / 7.85 | 722 |
| off | on | none | -1 | 2000 B | 0 | 525 | 1657 / 7719 | 4150 | 0/0/0 | 0 / 7 | 7 | 313 / 552 | 68 / 1 / 1 | 0 | 0 | 6320 | - | 31.09 / 7.93 | 725 |
| off | on | none | -1 | 2000 B | 1 | 525 | 1521 / 6263 | 4174 | 0/0/0 | 0 / 7 | 7 | 283 / 569 | 68 / 1 / 1 | 0 | 0 | 6320 | - | 30.96 / 7.95 | 730 |
| off | off | none | -1 | 2000 B | 1 | 525 | 1605 / 6930 | 4081 | 0/0/0 | 0 / 0 | 1 | 159 / 2869 | 68 / 2 / 0 | 3 | 33610 | 8288 | - | 56.37 / 7.85 | 717 |
| off | off | none | -1 | 2000 B | 2 | 526 | 1510 / 7017 | 4036 | 0/0/0 | 0 / 0 | 1 | 155 / 2723 | 68 / 2 / 0 | 3 | 33600 | 8287 | - | 55.78 / 7.85 | 722 |
| off | on | none | -1 | 2000 B | 2 | 524 | 1811 / 8112 | 4071 | 0/0/0 | 0 / 7 | 7 | 299 / 574 | 67 / 1 / 1 | 0 | 0 | 6320 | - | 30.93 / 7.93 | 729 |
| off | off | none | 1s | 2000 B | 0 | 526 | 1641 / 7154 | 3947 | 0/0/0 | 0 / 0 | 1 | 199 / 15147 | 84 / 1 / 1 | 2 | 31930 | 8288 | - | 49.23 / 8.57 | 784 |
| off | on | none | 1s | 2000 B | 0 | 529 | 1707 / 7782 | 3953 | 0/0/0 | 7 / 0 | 7 | 307 / 580 | 67 / 1 / 1 | 0 | 0 | 6400 | - | 31.00 / 8.68 | 798 |
| off | on | none | 1s | 2000 B | 1 | 526 | 1751 / 7833 | 4126 | 0/0/0 | 7 / 0 | 7 | 281 / 559 | 66 / 1 / 1 | 0 | 0 | 6320 | - | 31.06 / 8.66 | 795 |
| off | off | none | 1s | 2000 B | 1 | 529 | 1603 / 7051 | 4203 | 0/0/0 | 0 / 0 | 1 | 164 / 15856 | 86 / 1 / 1 | 2 | 31840 | 8288 | - | 49.25 / 8.60 | 787 |
| off | off | none | 1s | 2000 B | 2 | 528 | 1635 / 7127 | 4076 | 0/0/0 | 0 / 0 | 1 | 168 / 15785 | 84 / 1 / 1 | 2 | 32440 | 8288 | - | 48.98 / 8.58 | 789 |
| off | on | none | 1s | 2000 B | 2 | 528 | 1619 / 6762 | 4113 | 0/0/0 | 8 / 0 | 8 | 324 / 564 | 65 / 1 / 1 | 0 | 0 | 6400 | - | 31.05 / 8.68 | 797 |

### Reading

- **Drops.** With the switch off, all 18 runs dropped records: 370 to 3,460 with client refreshes, 12,540 to 12,920 with none, and 31,840 to 33,610 with 2,000 B documents. With it on, all 18 dropped none. Kept records peaked at 15,000 to 16,880 (200 B) and 6,320 to 6,400 (2,000 B: the off cells stop at 8,288 records, the 16 MiB byte bound at about 2,024 B a record, so on peaked at 76 to 77% of it, just past the three quarters where pressure starts).
- **Visibility p99.** With client refreshes the p99 halved in every run (19.1 to 21.5 s off, 9.3 to 11.6 s on). Without client refreshes at 200 B, off was 231 to 281 ms and on 225 to 292 ms: the ranges overlap, so the first run's 226 to 281 ms rise is not repeated. With 2,000 B documents the p99 of the samples that completed fell from 2.5 to 2.9 s (`-1`) and 15.1 to 15.9 s (`1s`) to 552 to 580 ms. These p99s leave out samples the probe gave up on (30 s) or the cell's end cut: every no-refresh run had at least one (1 to 2 gave up, 0 to 1 cut, against 65 to 131 samples), so counting them puts p99 at or past 30 s, off and on alike, in those cells. What the no-refresh rows show is the completed samples' spread and the give-up counts (2 off against 1 on in the `-1` pair, 1 against 1 in the `1s` pair); why each such run gives up on about one sample is not known. The 200 B no-refresh p99s are understated the same way. The 9 to 12 s p99 left in the cells with client refreshes is still not explained.
- **Visibility p50.** The same off and on at 200 B (84 to 109 ms). With 2,000 B documents it rose by about 130 ms in both new pairs (155 to 199 ms off, 281 to 324 ms on; the ranges do not overlap). The cause is not known. Each p99 rests on 65 to 214 samples, so it is close to a run's slowest sample. Samples refused rose from 2 to 3 a run with the switch on in the cells with client refreshes.
- **Writes.** Write p99 from due, mean of three runs off then on: 7,658 / 7,957 (gate off, +3.9%), 6,795 / 7,259 (enforce, +6.8%), 7,042 / 7,280 (slow holder, +3.4%), 7,798 / 8,133 (no refreshes, +4.3%), 7,012 / 7,365 (`-1` 2,000 B, +5.0%), 7,111 / 7,459 (`1s` 2,000 B, +4.9%). All six pair means rose (13 of 18 run-to-run comparisons), with the enforce pair past 5%. Within one cell the runs spread by up to 35% (6,791 to 9,141 ms in the no-refresh on cell), more than any pair's difference, so three runs cannot resolve a 5% limit. Every cell failed about 4,000 bulks (3,851 to 4,203), off and on alike, nearly all 429s from slow appends; a closed-loop client behind that throttle is the likely source of the multi-second p99, but no row ties the two, and what makes appends slow is not known.
- **PUTs.** The switch adds 1 to 7 register writes a 90 s run. Raw PUTs, mean off then on: 792 / 795, 788 / 793, 787 / 791, 791 / 792, 720 / 728, 787 / 797, so 1 to 10 more PUTs a run (at most 0.11 a second, 1.3%). The PUT deltas do not track the register-write deltas exactly (+3 PUTs for +1 register write in the gate-off pair; +7.7 for 6 extra full publishes in the `-1` pair), so what else moved is not known.
- **GETs.** Lower with the switch on in every pair: 40.8 to 38.7, 13.8 to 11.5, 15.5 to 13.5, 43.2 to 33.7, 55.9 to 31.0 and 49.2 to 31.0 a second. The rig does not split GETs by caller, and they include its own probe's register reads (up to 2 a second while the register is unwritten, most in the `-1` off cells, a small part of those cells' 25 a second gap); the larger falls are in the cells that dropped most with the switch off.

### Second decision

Two reviews disagreed (one: keep false and rerun open-loop; the other: set true and judge requests by net cost), and a tie-break chose false until an open-loop rerun (2026-12-10). Reasons: the rule allows a default on only with write p99 within 5%, and all six pair means rose (+3.4 to +6.8%, the enforce pair past 5%; six of six the same sign), which this saturated closed-loop rig cannot resolve; calling it unresolvable and shipping would turn an unmet condition into a pass. The visible p50 rise at 2,000 B is not explained. Staying false keeps today's behaviour. All three agreed the switch's request cost should be judged as the principle says (no extra S3 requests, by price), not by PUTs alone: P5 is amended so, before the rerun. The rerun, with its rules written first:

1. An open-loop client at a fixed rate below saturation and above the drop threshold: about 400 documents a second at 200 B, about 200 at 2,000 B; bulks failed near zero and reported. If the rig cannot get below saturation there, what makes appends slow is fixed first.
2. At least five runs a side, alternating order; pair mean and spread of write p50 and p99.
3. PUTs split by kind and GETs by caller, so the net request cost is shown.
4. The 2,000 B visible p50 rise explained, or bounded and stated as a cost.

The switch turns on if write p99 is within 5%, drops and visible p99 still improve, and requests by price are no higher. The rerun also counts samples given up on or cut into the visibility percentiles (as at least 30 s), so p99 is not understated.

## Not measured

- Rates above what the closed-loop client reaches (about 530 a second); P4's derived ceiling is not checked.
- Node-bound pressure (many shards on one node). (The full-publish path ran in the second run's `-1` pair.)
- Records much larger than 2,000 B.
- CPU, including the pass's walk of the keep under its lock.
