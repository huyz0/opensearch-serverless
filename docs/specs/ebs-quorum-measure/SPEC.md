# Quorum write log: measurements

Status: slice 5 of [ADR 0901](../../adr/0901-quorum-write-log-for-ebs-indices.md), decided 2026-12-09 after two design reviews (see Design reviews). Slices 1 to 4 are built ([ebs-quorum-log](../ebs-quorum-log/SPEC.md), [ebs-quorum-writer](../ebs-quorum-writer/SPEC.md), [ebs-quorum-takeover](../ebs-quorum-takeover/SPEC.md), [ebs-quorum-upkeep](../ebs-quorum-upkeep/SPEC.md)). Creating an `ebs` index still answers 501; nothing here changes behaviour or a default. 5a done; 5b found that quorum entries' headers grow with the unpublished span (RESULTS), so measurements 2 to 5 and a rerun of 1 wait for that format fix, specified separately.

## Problem

ADR 0901 ("Measurements required before any default") asks for five numbers before the quorum log can be anyone's default: write p99 and throughput against the S3 log (and `async`), takeover time against the S3 fence and replay (also with one slow peer), recovery bytes with and without the LAC bound, cross-AZ bytes a write against the S3 PUTs saved, and the replica fsync rate at the chosen window floor. 2f measured only the quorum log's own latency against its window floor.

## What already exists

- `crates/writer/tests/it/quorum_log/measure.rs` (now `measure/mod.rs`; ignored, `--release`): closed-loop writers on a quorum committer whose peers answer after an emulated round trip (`Mode::Slow`), printing acks/s, windows/s, p50/p99/max.
- The writer test rig (`quorum_log/rig.rs`): in-process replicas on the sandbox disk, a `Link` peer with per-node modes and call counters; `close_epoch`; `NodeLogTakeover::quorum`.
- The S3 emulator with per-operation injected latency (`Emulator::set_latency`, `Latency`), the S3 committer (`NodeLogCommitter::new`), its takeover (`NodeLogTakeover::new`).
- Replica `Stats{groups, entries, journal_bytes}`: `groups` counts fsynced groups.

## Decisions

### M1. Ignored tests, run by hand in release

Each measurement is an `#[ignore]` test in the writer's `it` test binary (the node's for the encoder), printing one line per configuration, run with `cargo test --release ... -- --ignored --nocapture`, parameters from `QUORUM_MEASURE_*` env (test-only knobs, not product settings). Numbers are provisional (sandbox disk, emulated round trips and S3 latency) and recorded in `RESULTS.md` with the command, the date and the build; `VERIFIED.md` points each AC at its test.

### M2. What stands in for the network, S3 and the register

- Cross-AZ round trip: the rig gains `Mode::Jittered` (exponential around the mean, a generator per thread: the distribution repeats, the draws do not; test rig only); means 0.5 ms and 2 ms (assumption). Bandwidth and queueing are not modelled (stated).
- S3: emulator PUT 20 ms + up to 20 ms jitter, and a tail case 20 ms + up to 80 ms; GET 10 ms + 5 ms (takeover; the write path makes no GET). The emulator's jitter is bounded, so any p99 that rests on it is an emulator artefact (stated). The S3 committer runs at its 100 ms window, the smallest `serverless.wal.node_log.window_millis` allows, with no PUT budget (the default).
- Register: the quorum log's register gets the same S3 latency (a `StateStore` wrapper in the rig: the S3 register is today's backend), so a takeover pays its CAS writes as the S3 fence pays its PUTs; CAS counts are printed. Built with the takeover measurement (5b); measurement 1 opens its epoch before timing, on an in-memory register.
- Every quorum run asserts zero S3 requests on its emulated store (nothing falls back to S3).

### M3. The numbers

1. **Write** ([ADR 0901](../../adr/0901-quorum-write-log-for-ebs-indices.md) first bullet): writers 1, 8, 64 closed-loop and with 20 ms mean think time, records 200 B and 16 KiB; quorum log (window 0) against the S3 log; acks/s, MB/s, p50, p99, max, and, side by side as counts, S3 PUTs and peer runs a thousand acks; process CPU seconds a thousand acks (getrusage, whole process, rough). Also with one of the two peers slow (50 ms mean): the quorum log should hide it. **`async` bound**: on `ebs` `async` is acked as `request` is (ebs-quorum-upkeep U5), so no `async` path exists; the run splits each quorum ack into the own copy's append-and-fsync and the faster peer's run, giving the ack a faithful `async` could reach. Labelled a bound, not an `async` measurement. As built (5a): the bound is the quorum ack with peers at round trip 0 (own append and fsync plus one peer's on the same disk), not a per-ack split; CPU comes from `/proc/self/stat`. Quorum runs use the production ack timeout (2 s): the rig's 500 ms one failed commits on sandbox fsync stalls. The S3 log's `async` acks at once and may lose one window (stated, not measured).
2. **Takeover**: a predecessor logs N entries over 4 shards and stops; N = one minute of measurement 1's 8-writer throughput, and 10x that. Two cases: process crash (the writer's own replica reachable: seal quorum = own + fastest peer) and AZ loss (own replica down: both survivors needed), the latter also with one survivor slow (50 ms). Time to close (seal, recover, register CAS) plus replay of every shard through the takeover reader, against the S3 fence plus replay of the same records. Replayed records are checked equal to the logged ones. Not measured but stated: writer AZ lost plus one more peer down = no seal quorum, the shards stay unwritable until a peer returns (the S3 fence has no such case). As built (5b): ten times N is reached by committing batches of 10 records, so it has about N's entries at ten times the bytes; the register's summed waits are printed with its call counts.
3. **Recovery bytes**: AZ-loss case, one survivor lagging the other by K entries (0, 100, 1,000; K at most `lag_entries`, above which the writer drops a peer), produced by stopping the writer while that peer is down. Three figures from one run: bytes recovered as built (each lagging replica from its own last entry to `L`: bounded by lag), the ADR's bound (entries in (LAC, `L`]), and from the trim point to `L` (no bound). RESULTS says recovery as built is bounded by lag, not by LAC: it re-replicates more than the ADR describes.
4. **Cross-AZ bytes** (first bullet's cost and the fourth's): request and reply bytes of the real peer transport encoding (`oss_transport::actions::quorum_log` messages plus the signed header), for measurement 1's actual windows a second and record sizes, times two peers; the per-shard index (the window header's shard index) is inside the frames and counted; TCP/TLS overhead stated as an assumption. Also the bytes a takeover reads (measurement 2) and recovers (measurement 3). The S3 log's PUTs scale with windows (about ten a second per busy node at 100 ms) and the quorum log's bytes with data, so the break-even is a byte rate per node: `PUTs/s saved x PUT price / (2 peers x cross-AZ price per GB both ways)`, with prices and their date stated in RESULTS. As built (5c): the rig's peer link encodes each call and answer with the transport's frame encoder, signed MAC header and quorum log messages, with deployment-length node ids; incarnation calls are not counted.
5. **Fsync and IOPS** (fifth bullet): three nodes, each writing at measurement 1's loads and each a peer of the other two, one journal each (all in one process); replica groups a second, entries a group and journal bytes a second per node, at window 0 and 250 us; IOPS derived from groups and bytes under a stated EBS I/O-size rule (assumption). Sandbox disk latency says nothing about EBS: counts are reported, latencies are not. As built (5c): a disk wrapper counts appended bytes and fsyncs; the replica's own count gives groups and entries.

### M4. What the numbers decide

Nothing flips. RESULTS reports the numbers, and lists what this slice does not cover and what is still needed before the `ebs` 501 lifts: ADR 0900's other conditions (a cross-AZ `StateStore`, copies and repair, meter cost classes), ADR 0901's model check or deterministic simulation, ensemble change (stall while a peer is down), a throughput ceiling and memory peak under load, refresh lag and AZ re-copy. ADR 0901's measurement section links RESULTS.

## Acceptance criteria

- AC-1: measurement 1 prints, per configuration and for both logs, acks/s, MB/s, p50, p99, max, S3 PUTs and peer runs a thousand acks and CPU seconds a thousand acks, the slow-peer rows, and the `async` bound (as built: the quorum ack at round trip 0); a quorum run with any S3 request fails; RESULTS records a run.
- AC-2: measurement 2 prints close, replay and total time and register CAS count for crash, AZ loss and AZ loss with a slow survivor, and S3 fence plus replay time, at both sizes; replayed records equal logged ones (checked); RESULTS records a run.
- AC-3: measurement 3 prints the three figures for each K; recovered entries equal K (checked, in that setup); RESULTS records a run.
- AC-4: measurement 4 prints encoded request and reply bytes a write per configuration and takeover/recovery bytes; RESULTS gives the break-even byte rate formula and values with the prices assumed.
- AC-5: measurement 5 prints groups/s, entries a group and journal bytes/s per node for the symmetric three-node run; RESULTS gives derived IOPS with its assumption.
- AC-6: ADR 0901 links RESULTS; no default or setting changes.

## Sub-slices

- 5a: rig jitter, measurement 1 (write, slow peer, `async` bound, CPU).
- 5b: register latency, measurements 2 and 3 (takeover, recovery).
- 5c: measurements 4 and 5 (bytes, fsync), RESULTS complete, ADR link.

## Design reviews

Two independent reviews of the draft (2026-12-09), each briefed with the draft, ADRs 0900 and 0901 and the harness: both "accept with changes", no conflicting changes, so no tie-break. Folded in: jitter on peers and PUTs (fixed sleeps make p99 repeat window arithmetic); the S3 window is the setting's minimum; zero-S3 assertion for quorum runs; an `async` bound from splitting the ack instead of "not applicable"; takeover crash vs AZ-loss cases (the slow peer matters only in the latter), register latency, N from measured throughput; recovery measured against both the ADR's LAC bound and no bound (as built it is bounded by lag); cross-AZ bytes from the real encoder and break-even as a byte rate per node (PUTs scale with windows); per-node fsync from a symmetric three-node run plus IOPS; RESULTS decides nothing and lists unmet conditions (model check, cross-AZ register, ensemble change, throughput ceiling, memory). Deferred to that list: peer-down write stall (needs ensemble change), throughput ceiling sweep, memory peak.
