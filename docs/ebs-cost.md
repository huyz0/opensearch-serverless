# What an EBS-mode node costs: a worked example

**Provisional.** Every measured figure here comes from the sandbox (one process, an emulated object store, the sandbox disk); every price is a list price read on the date given. Neither is a quote. Recompute with your own node's counts and your own prices, as the last section shows.

This page compares the line items that change when a node's writes go to the quorum write log instead of the S3 log, for one example node over a 30-day month (2,592,000 seconds), and adds what an `ebs` index's segments cost on node disks instead of in the bucket: the cross-zone bytes of copying them, their capacity, and the re-copy after a zone loss. It does not price what both modes pay alike: register requests, searches, the node's instance.

## Prices

AWS us-east-1 list prices, read 2026-12-10 (the AWS S3 and EBS pricing pages; the cross-zone rate as AWS bills it, on each side):

| Item | Price | Assumed for |
|---|---:|---|
| S3 Standard PUT (and LIST) | $0.005 a thousand | the S3 log's window writes |
| S3 Standard GET | $0.0004 a thousand | re-copies from the object store |
| Data between zones | $0.01 a GB each side, so $0.02 a GB moved | quorum log appends, peer reads |
| EBS gp3 capacity | $0.08 a GB-month | replica journal and local copies |
| EBS gp3 IOPS past 3,000 | $0.005 an IOPS-month | the replica's disk work |
| EBS gp3 throughput past 125 MB/s | $0.04 a MB/s-month | the same |

## Inputs

Measured, by heading of [the quorum log measurements](specs/ebs-quorum-measure/RESULTS.md):

| Input | Light node | Heavy node | Source |
|---|---:|---:|---|
| Load | 8 writers, 200 B records, 20 ms think | 8 writers, 16 KiB records, 20 ms think | Measurement 4 and 5 rows of that load |
| Acknowledged writes a second | 355 | 357 | Measurement 4 |
| Cross-zone bytes, both peers, both ways | 0.40 MB/s | 11.9 MB/s | Measurement 4 |
| Replica groups (one write and one fsync) a second | 825 | 794 | Measurement 5, window 0 |
| Replica journal bytes | 0.40 MB/s | 17.0 MB/s | Measurement 5, window 0 |

Assumed:

- The S3 log writes one PUT a 100 ms window while busy: 10 PUTs a second (the default window, as Measurement 4 assumes).
- The node's EBS volume holds the replica journal at its default cap (`serverless.wal.node_log.quorum.replica.max_bytes`, 64 GiB) beside 500 GB of local copies. The copies are kept in both modes once copy holders are on (`serverless.copies.holder.enabled`), so their capacity ($40 a month) and their disk work are left out of the comparison; only the journal is EBS mode's own. A node's copies' disk work is in its stats (below).
- IOPS by the pessimistic rule: each group a write and a sync, so twice the groups a second. Measurement 5's rule (the optimistic one) counts the write only.
- An `ebs` index puts no segment object in the bucket: its published files live only on the writer's disk and on holders, and holders copy them from the writer or from other holders over the transport. With the default rule (2 copies in 2 zones, the writer's own included) every published segment byte crosses a zone once. Merges rewrite each ingested byte 2.3 to 9.3 times, about 3.8 at the default merge policy for a 256 MiB shard ([merge copies results](specs/ebs-merge-copies/RESULTS.md)), so 1 MB/s ingested is taken as 3.8 MB/s of copies.
- A zone loss re-copies the copies its nodes held from the survivors, across zones: 500 GB is 500 GB of cross-zone bytes. A `hybrid` index has nothing to re-copy; its next reads are GETs from the bucket (at 8 MiB a range, assumed, 500 GB is about 60,000 GETs).
- Copies at rest: two gp3 copies of each byte, against one S3 Standard copy (about $0.023 a GB-month, not re-read on the date above).

## The month

| Line item | Light node | Heavy node | How |
|---|---:|---:|---|
| S3 log PUTs (S3-backed mode only) | $129.60 | $129.60 | 10 a second x 2,592,000 s x $0.005 / 1,000 |
| Quorum log cross-zone bytes (EBS mode only) | $20.74 | $616.90 | MB/s x 2,592,000 s / 1,000 MB a GB x $0.02 |
| EBS capacity of the 64 GiB journal (EBS mode) | $5.50 | $5.50 | 68.7 GB x $0.08 |
| EBS IOPS past the baseline | $0 | $0 | 1,650 and 1,588 IOPS (pessimistic) are under 3,000 |
| EBS throughput past the baseline | $0 | $0 | 0.40 and 17.0 MB/s are under 125 MB/s |
| Segment copies across zones, per MB/s ingested (EBS mode) | $197 | $197 | 3.8 MB/s x 2,592,000 s / 1,000 x $0.02 |
| Copies at rest, per 100 GB of index (EBS mode) | $16.00 | $16.00 | 2 copies x 100 GB x $0.08 (S3 Standard: about $2.30) |
| Re-copy after one zone loss of 500 GB (once, EBS mode) | $10.00 | $10.00 | 500 GB x $0.02; a `hybrid` cold start is about 60,000 GETs, $0.02 |

- **Light node:** EBS mode's log costs about $26 a month against $130 of S3 log PUTs: cheaper, because 0.40 MB/s of cross-zone bytes cost less than ten PUTs a second. The log is the whole story only for the middle option, a `hybrid` index with `index.serverless.write_log: quorum`, whose segments stay in the bucket; an `ebs` index adds its segment copies and storage (the next rows), which grow with bytes ingested and kept. Measurement 4's break-even agrees: the node writes about 0.07 MB/s of record bytes (355 a second of 200 B), under the 0.4 to 0.8 MB/s of small records a node below which the quorum log's bytes cost less than the PUTs they save.
- **Heavy node:** about $622 for the log against $130: the cross-zone bytes of large records cost almost five times the PUTs, and the gap grows with the write rate (the PUTs do not).
- **Segments:** each MB/s ingested into an `ebs` index costs about $197 a month of copy bytes at the measured merge ratio, and each GB kept costs two gp3 GB-months, about seven times its S3 Standard price. A light node ingesting 0.07 MB/s adds about $14 a month of copies; a heavy one at 5.8 MB/s (357 records of 16 KiB a second) about $1,150.
- **What tips it:** bytes written, not writes. The S3 log's cost is per window and flat; the quorum log's is per byte, twice over (two peers).
- **What the example leaves out:** at 64 closed-loop writers of 16 KiB records a node writes 250 to 280 MB/s of journal (Measurement 5), past gp3's 125 MB/s baseline: provisioned throughput then costs $0.04 a MB/s-month past it, about $6 a month for 280 MB/s, small beside that load's cross-zone bytes (236 MB/s, about $12,200 a month). The file system's own journal writes, which Measurement 5 says could double the small-record IOPS, are inside the pessimistic rule here.
- **State operations are counted once.** A writer opens a quorum log epoch with 2 register calls (the cost budget `ebs.quorum_log.open_epoch.state_ops`), and appends make none (`ebs.quorum_log.append.state_ops`, 0). On the object-store backend each call is also one S3 request: one cost seen two ways, never added together. At one epoch a writer start or roll it is cents a month, left out above.

## Your own node

`GET /_nodes/_local/stats/serverless_cost` gives totals since the node started ([compatibility](compatibility.md)). Take two samples an interval apart and divide the differences by the interval:

- `transport.cross_zone.actions`: cross-zone bytes a second by action; the quorum log's are `internal:serverless/log/append`, `/recover`, `/read`, `/seal` and `/incarnation`. `transport.cross_zone.sent` plus `.received` counts every action, copy confirmations too, so for the quorum log alone it is an upper bound. A node counts only the calls it starts, so sum every node's for a fleet.
- `heartbeat.store_checks`: judgements a second that went to the stored lease outside the anchor stamp (zero while `serverless.lease.heartbeat` is off): each is at least one lease read, and a verdict also swaps the lease and the members index and takes a verdict slot (`verdicts`); `heartbeat.held_fresh` counts the judgements that needed no request.
- `disk.quorum_log.iops_pessimistic` and `disk.local_copies.iops_pessimistic`: IOPS (the optimistic figures assume a sync costs no I/O; the truth is between). Reads count page cache hits, so they are an upper bound.
- `disk.quorum_log.write_bytes` plus `disk.local_copies.write_bytes`: throughput written.
- `state_ops`: register calls by kind, each also an object-store request on this backend (a `list` can be more than one LIST).

Then put those rates in the table above in place of the measured ones.
