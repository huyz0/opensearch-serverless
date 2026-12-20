# Results: refresh lag while publishes wait on copies

Provisional. One sandbox, all three nodes in one process, the in-process S3 emulator behind its HTTP front end with the Java shell's latency profile (GET 20-30 ms, PUT 40-60 ms). Run on 2026-12-09 with `cargo test --release -p oss-node --all-features --test ebs_refresh_gate_measure -- --ignored --nocapture`, with `REFRESH_GATE_MEASURE_SECS=90` set. The gate-off rows come from one run. That run stopped at the first observe cell because of a warm-up bug. The other rows come from a rerun from row 6 (`REFRESH_GATE_MEASURE_FROM=6`), after the warm-up was fixed. The off cells do not use that warm-up. This file decides nothing.

## Setup

- **Fleet:** a fresh fleet for each cell, so the keep, its high marks and the CPU belong to that cell alone. The fleet is n1 and n3 in zone az1 and n2 in az2. Each node has a local copy directory, and holders are on.
- **Copy rule:** 2 copies in 2 zones (`serverless.copies.min`, `min_zones`). The gate mode (`serverless.copies.publish_gate`) and visibility (`serverless.search.refresh_visibility`) are written to the cluster register before the nodes start.
- **Index:** one shard, `index.refresh_interval` 1s. Commit staging is on, with the default checkpoint of 60 s (`serverless.wal.node_log.commits.checkpoint_millis`).
- **Writes:** paced bulks of 200-byte documents, sent to the owner's node. At 10 a second, each bulk holds one document; above that, ten. Each client thread sends one bulk a second.
- **Readers and probes:**
  - one refresh a second through the owner;
  - the reader probe counts on another node every 250 ms and records the time from the latest ack until the count covers it;
  - the keep probe reads the owner's `serverless_tail` every 500 ms. Keep age is the ack time of the oldest record still kept.
- **Warm-up:** under enforce, a cell starts only after one commit has passed the gate.
  - A fresh fleet's first gated commits come up short or find too few candidates until every holder's lease is current.
  - The other cells started 3 s after the first write.
- **Commits:** register writes, counted from the register's generation.
- **GETs and PUTs:** the whole fleet's requests, including leases and membership, divided by commits, then by seconds.
- **CPU:** the process's CPU divided by three.
- **Slow-holder row:** the last row sets `indices.replication.max_bytes_per_sec` to 256kb for every holder. With 2 copies the one holder is the slow one.

| gate | visibility | docs/s | acked/s | refresh p50 / p99 ms | fell back / failed / refreshes | visible p50 / p99 ms | keep age p99 / max ms | kept max records / bytes | dropped | commits | gate ms a commit | short/busy | GETs / PUTs a commit | GETs / PUTs a second | CPU s a node |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| off | everywhere | 10 | 10 | 2 / 85 | 0/0/90 | 85 / 211 | 60904 / 61405 | 615 / 133 KiB | 0 | 1 | - | 0/0 | 2834.0 / 730.0 | 31.2 / 8.0 | 2.0 |
| off | everywhere | 100 | 100 | 2 / 85 | 0/0/90 | 117 / 295 | 60399 / 60900 | 6100 / 1332 KiB | 0 | 1 | - | 0/0 | 2833.0 / 727.0 | 31.1 / 8.0 | 6.4 |
| off | everywhere | 1000 | 528 | 4 / 229 | 2/0/90 | 91 / 19363 | 37924 / 37963 | 20000 / 4400 KiB | 760 | 2 | - | 0/0 | 1834.5 / 396.5 | 40.0 / 8.6 | 19.1 |
| off | owner | 10 | 10 | 288 / 408 | 90/0/90 | 87 / 208 | 958 / 973 | 11 / 2 KiB | 0 | 90 | - | 0/0 | 31.6 / 9.3 | 31.3 / 9.2 | 2.2 |
| off | owner | 100 | 100 | 286 / 404 | 90/0/90 | 120 / 257 | 948 / 956 | 100 / 21 KiB | 0 | 90 | - | 0/0 | 31.5 / 9.4 | 31.2 / 9.3 | 6.6 |
| off | owner | 1000 | 522 | 251 / 411 | 90/0/90 | 106 / 212 | 1030 / 1083 | 560 / 123 KiB | 0 | 90 | - | 0/0 | 31.5 / 10.0 | 31.1 / 9.9 | 10.9 |
| observe | everywhere | 10 | 10 | 2 / 78 | 0/0/90 | 92 / 210 | 60901 / 61402 | 615 / 133 KiB | 0 | 1 | 148 | 0/0 | 2843.0 / 708.0 | 31.3 / 7.8 | 1.7 |
| observe | everywhere | 100 | 100 | 2 / 83 | 0/0/90 | 113 / 262 | 60907 / 61407 | 6150 / 1343 KiB | 0 | 1 | 172 | 0/0 | 2840.0 / 716.0 | 31.2 / 7.9 | 5.5 |
| observe | everywhere | 1000 | 529 | 4 / 695 | 2/0/90 | 98 / 19633 | 37722 / 37769 | 20000 / 4414 KiB | 770 | 2 | 392 | 0/0 | 1858.5 / 397.5 | 40.5 / 8.7 | 19.3 |
| observe | owner | 10 | 10 | 305 / 439 | 90/0/90 | 90 / 209 | 930 / 934 | 11 / 2 KiB | 0 | 90 | 42 | 25/0 | 33.1 / 9.1 | 32.7 / 9.0 | 1.8 |
| observe | owner | 100 | 100 | 299 / 527 | 90/0/90 | 111 / 239 | 937 / 941 | 100 / 21 KiB | 0 | 90 | 41 | 25/0 | 33.1 / 9.2 | 32.7 / 9.1 | 5.4 |
| observe | owner | 1000 | 521 | 283 / 499 | 90/0/90 | 111 / 222 | 1028 / 1046 | 560 / 123 KiB | 0 | 90 | 41 | 25/0 | 33.1 / 10.1 | 32.6 / 9.9 | 9.3 |
| enforce | everywhere | 10 | 10 | 2 / 107 | 0/0/90 | 88 / 209 | 60906 / 61407 | 616 / 133 KiB | 0 | 1 | 151 | 0/0 | 368.0 / 719.0 | 4.0 / 7.9 | 2.2 |
| enforce | everywhere | 100 | 100 | 3 / 31 | 0/0/90 | 105 / 277 | 61408 / 61909 | 6210 / 1356 KiB | 0 | 1 | 257 | 0/0 | 373.0 / 722.0 | 4.1 / 7.9 | 5.9 |
| enforce | everywhere | 1000 | 529 | 4 / 659 | 2/0/90 | 97 / 19296 | 37830 / 37882 | 20000 / 4414 KiB | 1050 | 2 | 224 | 0/0 | 602.0 / 394.5 | 13.1 / 8.6 | 19.0 |
| enforce | owner | 10 | 10 | 345 / 445 | 89/0/90 | 90 / 215 | 954 / 956 | 10 / 2 KiB | 0 | 89 | 53 | 0/0 | 6.1 / 9.3 | 6.0 / 9.1 | 2.2 |
| enforce | owner | 100 | 100 | 349 / 440 | 89/0/90 | 119 / 240 | 948 / 959 | 100 / 21 KiB | 0 | 89 | 54 | 0/0 | 6.1 / 9.4 | 6.0 / 9.2 | 6.0 |
| enforce | owner | 1000 | 522 | 298 / 435 | 89/0/90 | 96 / 187 | 1035 / 1074 | 560 / 123 KiB | 0 | 89 | 55 | 0/0 | 6.1 / 10.2 | 6.0 / 9.8 | 10.2 |
| enforce | everywhere | 1000 (holder 256kb/s) | 530 | 4 / 3296 | 2/0/88 | 93 / 20285 | 37759 / 37778 | 20000 / 4414 KiB | 2880 | 2 | 2105 | 0/0 | 613.0 / 392.0 | 13.5 / 8.6 | 20.2 |

## Reading

Each cell ran once, so the noise between runs is unknown.

- **Below the keep's bound, the default visibility hides the gate from clients.**
  - Under `everywhere`, a refresh answers from the tail in 2 to 4 ms at p50, in every mode.
  - At 10 and 100 a second, a non-owner node counts an acked write in about 85 to 120 ms at p50 and 200 to 300 ms at p99.
  - Gate mode makes no visible difference to either figure.
- **The keep reaches its bound before the staging checkpoint, gate on or off.**
  - **Below the bound:** under `everywhere`, a register write comes only at the 60 s checkpoint, so the oldest kept record reaches about 61 s at 10 and 100 a second.
  - **Above it:** at about 528 acked a second, the keep reaches its 20,000-record bound in every mode. The keep's maximum age is 37.8 to 38.0 s, about 20,000 / 528.
  - **The rate at which the bound is reached is derived, not measured.** For 200-byte documents it is about 333 records a second (20,000 / 60 s). Above about 840 kept bytes a record (16 MiB / 20,000; the rows show about 226 kept bytes per 200-byte document, overhead included), the 16 MiB byte bound is reached first.
- **What happens past the bound depends on the gate.**
  - Once records drop, the shard is no longer tail-searchable. The next client refresh falls back to a synchronous publish, which is a register swap through the copy gate. Records keep dropping until that swap lands.
  - In each 1,000-a-second cell:
    - two refreshes fell back to a publish (not gated with the gate off);
    - two register writes landed;
    - records dropped: 760 with the gate off, 770 observing, 1,050 under enforce, and 2,880 with the slow holder.

    Divided by the acked rate and two events, that is about 0.7 s of writes dropped at each event with the gate off, about 1.0 s under enforce and about 2.7 s with the slow holder: a rough measure of how long each fallback publish took to land.
  - Refresh p99 (the slowest of 90 samples, 88 with the slow holder) was 229 ms with the gate off, 695 ms observing, 659 ms under enforce and 3,296 ms with the slow holder.
  - So above the bound, the gate is on the path that makes the readers whole again. Under enforce with a holder short or gone, that publish fails `CopiesShort`, as the booted AC-4 test shows.
- **The visibility stall is not explained.**
  - Visible p99 on the non-owner reached 19.3 to 20.3 s in every cell past the bound. By the estimate above, the covering commit (the refresh fallback's) landed within about 1 to 3 s of the first drop, so a covering commit alone does not explain the stall.
  - The probe cannot tell a refused shard from a low count. It takes one sample per stall, and it drops waits over 30 s or still open at the cell's end. The p99 therefore rests on a few samples.
- **Recovery here comes from the client's refresh once a second.**
  - With no client refresh, the lazy pass only stages, and the tail keeps its records until the staging checkpoint.
  - So the gap would plausibly last until that checkpoint fires. This was not measured.
- **A slow holder reaches clients past the bound.** With every holder copying at 256 KB/s:
  - gate time is about 2.1 s a commit, against 224 ms;
  - the slowest refresh took 3.3 s;
  - 88 refreshes ran instead of 90;
  - drops were 2.7 times higher.
- **`owner` pays the publish on every refresh.**
  - Refresh p50 is 251 to 305 ms with the gate off or observing, and 298 to 349 ms under enforce. That is 47 to 63 ms more than off at the same rate, and 15 to 50 ms more than observe. The p99 is about 400 to 530 ms.
  - Gate time is 41 to 55 ms a commit.
  - Under enforce, after the warm-up, 89 of 90 refreshes fell back to a publish and none failed. The other one probably had nothing unpublished; no counter shows it.
- **Requests: the "a commit" columns divide the whole fleet's requests by register writes, so they are mostly baseline.**
  - The enforce `everywhere` cells, with one register write in 90 s, show the baseline: about 4 GETs and 8 PUTs a second.
  - Against it, an enforce `owner` cell runs about 2 more GETs (at 10 and 100 a second) and 1.2 to 1.3 more PUTs a second than the `everywhere` cell at the same rate. That is per commit too, at about one commit a second.
  - The per-commit figures in rows with one or two commits mean nothing.
  - Averaged over each cell, GETs a second run:
    - about 31 in the off and observe cells at 10 and 100 a second, both visibilities;
    - 40.0 and 40.5 in the off and observe `everywhere` cells at 1,000 a second;
    - about 4 in the enforce `everywhere` cells at 10 and 100, 13.1 at 1,000, and 6.0 in the enforce `owner` cells.

    The cause is not explained. One candidate is that the enforce cells start later in the fleet's life, after the gate warm-up. Another is a steady background loop that depends on the mode. This needs a check, because requests are the bill.
  - The keep probe's register reads also count as GETs. They go through the metered emulator, about 2 a second, until the shard's register exists.
- **Warm-up:**
  - Under enforce, a fresh fleet's first gated commits come up short or find too few candidates. The code comment records one trial where the first pass came about 15 s in.
  - Observe shows about 25 shorts in each 90 s owner cell. When in the cell they happened was not recorded.

## What this can inform (each by its own reviews)

- **`serverless.copies.publish_gate` default.** The case for keeping `observe` is that observe never refuses a publish. Observe still runs the gate's round before a publish, so it does delay one: refresh p99 past the bound is 695 ms observing against 229 ms off. The case is not that the gate costs nothing:
  - below the keep's bound, enforce costs clients nothing under `everywhere`;
  - above it, enforce sits on the path that makes readers whole again.
- **`owner` under `enforce`.** It is workable in steady state, at 47 to 63 ms more a refresh than with the gate off.
- **The keep's bound against the staging checkpoint.** This is the limit to fix first. A shard writing more than about 333 records of 200 bytes a second drops from the keep before its commit lands. Candidate fixes:
  - a register write when the keep nears its bound;
  - a larger record bound;
  - refusing or slowing writes, the separate decision the spec left out.

## Harness limits

- **Rate:** the 1,000-a-second cells are a closed loop. There are 100 client threads, each with one bulk in flight, so 525 a second means about 1.9 s a bulk. Bulk latency was not reported, and failed bulks were not counted.
- **Kept maxima:** these are samples taken every 500 ms, not the stats' `high_records` and `high_bytes`.
- **Visibility p50:** it is an upper bound, because it includes the latest ack's age when the probe wakes.
- **CPU:** it is the whole process divided by three, including the emulator, its HTTP front end, the clients and the probes.
- **Lease TTL:** 10 s, the rig's.
- **Requests counted:** GETs are `Get` plus `GetRange`, and PUTs are `Put`. HEAD (billed as a GET), and COPY and LIST (billed as PUTs), are not counted.
- **Trial runs:** they polled settings every 100 ms, about 100 GETs a second for the fleet, so their request figures are not comparable.
- **Gate ms a commit:** it divides by the gate's own commits, which include staged ones, not by register writes.
- **Two code versions:** the off rows ran on the code before the warm-up fix. Off cells do not use that warm-up.

## Not measured

- Real S3 or several machines.
- Rates above about 525 a second.
- No client refreshes past the bound.
- Enforce with a holder stopped above the bound (the booted test covers a stopped holder at low rates).
- Several shards a node, where the node's 256 MiB keep bound applies.
- `serving` visibility.

## Also seen

- Trial runs of 30 s cells printed `local copy of <inline> at 0+69 failed: no such key` once in each enforce cell. The final run's output has no such line. The code points to a reader node's local copy trying to copy the in-memory empty commit of a never-written shard, which has no object (`<inline>` is that commit's key in crates/reader/src/empty_commit.rs). Not confirmed by a test; a follow-up.
