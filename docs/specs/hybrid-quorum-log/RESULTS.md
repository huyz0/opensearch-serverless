# Results: quorum write log for hybrid indices (spike)

Provisional. One 4-core sandbox, three nodes in three zones in one process, the S3 emulator behind its HTTP front end with the Java shell's latency profile (PUT 40 ms plus up to 20 ms, GET 20 ms plus up to 10 ms). Peer round trips are loopback, so the quorum ack figures are a floor: a real cross-zone round trip of about 1 to 2 ms adds to them. Run on 2026-12-09 with `HYBRID_QUORUM_MEASURE_SECS` at its default of 30: `cargo test --release -p oss-node --all-features --test hybrid_quorum_log_measure -- --ignored --nocapture`.

Load: open loop, 200-byte text field a document, one document a bulk at 10/s, ten at 100/s and 1,000/s, sent to the shard owner's node. Each cell is a fresh fleet. "Idle fleet" is the fleet's own PUT rate (leases, membership) over 10 s before the load, so the load's share is the PUT rate minus it.

| log | refresh | docs/s asked | docs/s acked | failed | bulk p50 / p99 ms | PUT/s (idle fleet) | GET/s | quorum appends/s | est. cross-zone KB/s | est. cross-zone $/month at $0.02/GB | PUT $/month at $0.005/1k | CPU s/s/node |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| s3 | 1s | 10 | 10 | 0 | 144.0 / 213.0 | 7.72 (1.60) | 3.73 | 0.0 | 0.0 | 0.00 | 100.00 | 0.01 |
| quorum | 1s | 10 | 10 | 0 | 1.5 / 28.9 | 1.94 (1.20) | 3.53 | 10.0 | 10.7 | 0.57 | 25.16 | 0.01 |
| quorum | 10s | 10 | 10 | 0 | 1.4 / 30.4 | 1.29 (1.20) | 3.46 | 10.0 | 10.7 | 0.57 | 16.78 | 0.01 |
| quorum | 30s | 10 | 10 | 0 | 1.4 / 25.4 | 1.23 (1.30) | 3.46 | 10.0 | 10.7 | 0.57 | 15.94 | 0.01 |
| s3 | 1s | 100 | 100 | 0 | 144.1 / 209.8 | 7.62 (1.60) | 3.71 | 0.0 | 0.0 | 0.00 | 98.80 | 0.01 |
| quorum | 1s | 100 | 100 | 0 | 1.6 / 25.9 | 1.91 (1.50) | 3.46 | 10.0 | 58.8 | 3.12 | 24.74 | 0.02 |
| quorum | 10s | 100 | 100 | 0 | 1.5 / 27.6 | 1.23 (1.50) | 3.46 | 10.0 | 58.8 | 3.12 | 15.94 | 0.01 |
| quorum | 30s | 100 | 100 | 0 | 1.6 / 27.6 | 1.20 (1.50) | 3.46 | 10.0 | 58.8 | 3.12 | 15.52 | 0.02 |
| s3 | 1s | 1000 | 527 | 13140 | 879.9 / 5161.3 | 8.54 (1.60) | 3.68 | 0.0 | 0.0 | 0.00 | 110.73 | 0.04 |
| quorum | 1s | 1000 | 998 | 60 | 1.0 / 4.4 | 2.00 (1.20) | 3.58 | 99.6 | 591.1 | 31.38 | 25.93 | 0.06 |
| quorum | 10s | 1000 | 998 | 60 | 1.0 / 6.0 | 1.32 (1.20) | 3.48 | 99.5 | 591.0 | 31.37 | 17.15 | 0.06 |
| quorum | 30s | 1000 | 998 | 60 | 1.0 / 3.5 | 1.32 (1.20) | 3.52 | 99.5 | 591.0 | 31.37 | 17.15 | 0.05 |

How the columns are made:

- **est. cross-zone KB/s**: twice (two peers) the acked bulk bodies' bytes plus 279 B a peer an append (the transport frame and signature measured in [ebs-quorum-measure](../ebs-quorum-measure/RESULTS.md)). The bulk body stands for the logged bytes; nothing counted the bytes on the wire. The writer's own replica is local.
- **PUT $/month**: every PUT the fleet made, including the idle fleet's, at the cell's rate for 30 days. **Cross-zone $/month**: at $0.01/GB out plus $0.01/GB in.

What the rows show:

- **Ack time.** At 10 and 100 docs/s, a bulk acked in about 144 ms p50 on the S3 log and about 1.5 ms p50 on the quorum log (p99 about 210 ms against about 26 to 30 ms).
- **PUTs.** Above the idle fleet, the S3 log cells added about 6 to 7 PUTs a second at every rate. The quorum cells at a 1 s refresh added about 0.4 to 0.8, and at 10 s or 30 s between -0.3 and +0.1: inside the idle baseline's spread between cells (1.2 to 1.6 PUT/s), so not told apart from none. Requests were not counted by key, so which PUTs the load caused is inferred.
- **Cross-zone bytes.** Grow with the load: about $0.57, $3.12 and $31 a month at 10, 100 and 1,000 documents a second of about 250 B each. The S3 log's load share, about 6 to 7 PUTs a second, is about $78 to $90 a month at every rate measured.
- **1,000 docs/s on the S3 log** acked 527 a second and refused 13,140 documents with 429 (an append taking about 5 s). Not explained; the S3 path is unchanged by this spike, and the rig runs three nodes, the emulator and 100 client threads on 4 cores. The quorum cells at that rate refused 60 documents each; the first refusal names the writer's admission limit of 4 (when the refusals fell was not recorded).

Not measured: many shards a node (where the publish interval decides more PUTs, since each publish writes a register and segment or pack blobs), a real cross-zone round trip, replica disk use over hours, takeover with a backlog of 10 s or 30 s, the tail keep's bound at a 30 s publish (20,000 records a shard), compression of the peer stream.
