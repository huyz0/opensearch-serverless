# EBS mode design

How an `ebs` index keeps its data on node disks, and why each piece is built the way it is. The default design is in [The write path](../design/write-path.md) and [The read path](../design/read-path.md); this page describes only what EBS mode changes. All figures are provisional sandbox numbers: one machine, emulated cross-zone round trips, emulated object-store latency.

## Requirements this page answers

- **Fast acknowledgements without giving up zone durability.** An acknowledged write must survive the loss of any one zone, before and after it is published, and be acknowledged in milliseconds rather than a 100 ms window.
- **Requests still scale with nodes and bytes.** No request, fsync or cross-zone call may scale with shards, documents or indices.
- **No lock or leader decides shard ownership.** Fencing stays compare-and-swap on registers; a paused or partitioned writer must already be safe.
- **Opt-in, and the default untouched.** A `hybrid` index must cost and behave exactly as before.

## Three seams

The code that EBS mode adds sits behind three seams, so the default paths are unchanged and each part has its own tests:

| Seam | Decides | `hybrid` | `ebs` |
|---|---|---|---|
| Log durability | where an acknowledged write is durable | the node's object-store write log | the node's quorum write log |
| `ShardCopier` | where a commit's segment files live | blobs in the bucket | files on the writer's disk and on holders |
| `StateStore` | where registers live (names, descriptors, heads, commits, leases) | the bucket | the bucket, or the state role's Raft groups |

```mermaid
sequenceDiagram
  participant C as Client
  participant W as Writer (zone A)
  participant P1 as Peer (zone B)
  participant P2 as Peer (zone C)
  participant H as Holder (zone B)
  participant R as Registers
  participant S as Search node
  C->>W: bulk
  par quorum write log
    W->>P1: append
    W->>P2: append
  end
  P1-->>W: fsynced
  W-->>C: acknowledged (own fsync and one peer)
  Note over W: refresh: searchable from the pushed tail
  Note over W: publish: keep own copy, pinned
  W->>H: copy these files
  H->>W: pull the new files
  H-->>W: fsynced, recorded, confirmed
  W->>R: swap the commit register (2 copies in 2 zones)
  S->>H: ranged reads, same zone first
```

## Writes: one quorum log per node

1. A bulk reaches the shard's writer, the rendezvous owner fenced by its shard head, as in `hybrid`.
2. The writer appends the records to its node's **quorum write log**: one log per node, never per shard. An epoch's ensemble is the writer's own replica plus two peers, each in a different zone from the writer and from each other. An append is acknowledged once the writer's copy and any one peer have fsynced it (a write quorum of 2 of 3). Appends are group-committed and pipelined: a window closes as soon as the previous append returns (`serverless.wal.node_log.quorum.window_micros` 0), so every shard's records on the node share one append and one fsync.
3. Refresh makes the writes searchable from the in-memory tail, as in `hybrid`.
4. The log is trimmed past a commit only after that commit is published.

**Fencing.** Each node's log has an epoch floor in an ensemble register. A successor raises the floor with a compare-and-swap, and replicas refuse appends from an older epoch, so a paused or partitioned writer cannot add to a log someone else has taken over. No lease is needed for correctness.

**Takeover.** A successor bumps the floor, seals the old epoch on two of its three replicas, recovers the tail up to the highest sealed entry, marks the epoch closed, then replays by sequence number as in `hybrid`. The seal and write quorums intersect, so every acknowledged entry is found. A model of seal and recovery (`docs/model/quorum-log`, model-checked) found a one-copy close wedge, fixed before `ebs` indices were accepted.

**A slow or lost peer.** The acknowledgement rides on the faster of the two peers. A peer that stays behind for `roll_after_seconds` (30) is replaced by rolling to a new epoch, and every shard publishes at once after the roll (`publish_on_roll`). With one zone lost and only three zones, the writer opens a *degraded* epoch with both peers in the one remaining other zone (`degraded_zones`, on by default), so every acknowledgement still lands in two zones; it returns to three zones once they are back.

**Backpressure.** Unpublished records pin the log. A shard holding unpublished records longer than `max_unpublished_millis` (10 minutes), or a node past `max_unpublished_bytes` (16 GiB), answers writes with 429 until publishes catch up.

## Publishing: copies before the commit

1. At publish the writer flushes the commit and **keeps its own copy** of the new files: fsynced, pinned and recorded in its holdings record.
2. Its **copy gate** asks holders, zones first, to copy the files. A holder pulls them from the writer or from another holder (same zone first) over a dedicated transport lane, fsyncs them, records the shard in its holdings record, and only then confirms.
3. When the copies meet the rule (`index.serverless.copies.min`, default 2, in `serverless.copies.min_zones`, default 2, the writer's own copy included), the writer swaps the commit register. The manifest names the holders that confirmed.

Each file is named in the manifest as a range of one of the writer's blobs (`t=<term>/<blob>@<offset>:<length>`); no segment object is written to the bucket. Older readers refuse this form, which is one of the ways the mode fails closed for binaries that do not know it.

**Holdings records and pins.** Each node keeps one holdings record naming the shards (not the commits) it holds, rewritten at placement rate, not publish rate. Repair of a lost node reads that one record. A holder pins the current and the previous commit's files of each shard, with the pin log fsynced before copying, so eviction, disk shedding and garbage collection never drop a copy that was counted.

## Reads: from holders, never the bucket

A search node reads a shard's files from its own local copies first. On a miss it reads ranges (at most 1 MiB a call) from holders: the holders the manifest names first, same zone before other zones, then live writers, then the placement ranking. There is no object-store fallback, because the bucket has nothing to give. If no holder answers within 5 s, the shard fails with a retryable 503 `no_shard_available_action_exception`. A background copier also fills the node's local copies from its peers.

## Repair, drain and scale-in

- **A holder is lost.** After its lease lapses and the grace `cluster.routing.allocation.unassigned.node_left.delayed_timeout` (1m; an index's `index.unassigned.node_left.delayed_timeout` can lengthen it) passes, a repair coordinator (the rendezvous winner over live nodes for the dead node's id) reads the dead node's holdings record and copies each listed shard back up to the rule from survivors. An `ebs` shard is never given up while `serverless.storage.ebs.enabled` is on.
- **A node leaves on purpose.** `POST /_serverless/drain` marks it draining, asks other nodes to confirm and pin each shard it holds, and reports `drained` only when the rule holds without it.
- **A node joins.** It copies from peers as it is asked to hold shards; nothing is read from the bucket.
- **Disk pressure.** A node reports a disk class in its lease from the stock disk watermarks. Full nodes are ranked last, a holder refuses new copies at the flood stage, and copies nobody asked for are shed past the high mark (an `ebs` copy only after another holder confirmed it).

## Where metadata and membership live

An `ebs` index moves its data off the bucket. Where its registers live is a separate, cluster-wide choice, made by four node settings, each `blob` (the bucket) by default or `group` (the state role):

| Node setting | Registers it moves | Needs |
|---|---|---|
| `serverless.state.backend` | Plugin registers: schedules, monitors, alerts, the anomaly-detection marker, ip2geo | voters named in `serverless.state.voters` |
| `serverless.state.metadata.backend` | The catalog: index names, descriptors, aliases, tombstones, change stripes | the plugin backend on `group` |
| `serverless.state.membership.backend` | Node leases, the members index, the lease digest and verdict slots | the catalog on `group`, and an address for every voter |
| `serverless.state.shards.backend` | Shard heads, head writers, commit registers, bucket manifests, point-in-time registers | leases on `group`; every index is then `ebs` |

`serverless.state.profile: ebs` sets all four to `group` at once; a backend set explicitly still wins. The first node to start records the cluster's choice in the cluster-settings register, and a node configured otherwise refuses to start, so a cluster never runs with two homes for one family of registers.

**The state role.** A node with `serverless.state.enabled` runs a replica of a Raft group of registers, built into the same binary. Each register is a linearizable key with a generation, so every compare-and-swap protocol of the bucket runs unchanged on it. Keys are split into ordered ranges, each its own group (a prefix listing stays on one group), and data groups can sit on subsets of a pool of state nodes. Idle groups go quiet (`serverless.state.quiesce_ticks`). Voters are fixed at bootstrap (`serverless.state.voters`, `id=node_id@host:port`), joined by seed (`serverless.state.join`), or taken from Kubernetes pods; the root group's members are changed one server at a time through `PUT /_serverless/state/members`. With leases on the group, voters are never found through leases alone: each address is confirmed by the transport handshake, so a cold restart of every node cannot deadlock. Raft decides only the order of register writes; it never decides who owns a shard, which stays with compare-and-swap on shard heads.

**Backups.** With `serverless.state.backup.enabled`, the root group's leader writes each group's snapshot to a file system or an S3-compatible store every 15 minutes, as a set that tiles the key space; `serverless.state.backup.restore_set` restores a new cluster from one.

**What stays in the bucket.** The cluster-settings register (read before a node's transport exists, and the home of the formation record), snapshots a take uploads, and the object-store write log of any `hybrid` index. With the default `blob` backends, every register stays in the bucket and only the data leaves it.

**Discovery.** Which nodes exist is told by `serverless.membership.provider`: `s3-lease` (the leases alone, the default), `seeds` (a first view from stock's `discovery.seed_hosts`, then views pulled from random peers), `kubernetes` (the pods of a service) or a plugin.

## Decisions and the alternatives rejected

| Decision | Why | Rejected |
|---|---|---|
| One quorum log per node | Requests and fsyncs scale with nodes; group commit batches every shard into one append | A log per shard: an fsync and two cross-zone calls per shard per window |
| Writer plus two peers in two other zones, write and seal quorum 2 | The quorums intersect, so a successor finds every acknowledged entry; one slow peer is hidden | Local fsync only (loses acknowledgements with the disk); peers in one zone (loses them with the zone) |
| Log fenced by a per-node epoch floor | A paused writer is refused by the replicas; no lease needed | Per-shard terms on a per-node log; shard heads moved onto the logs |
| Publish only after copies, trim only after publish | A zone loss can never lose an acknowledged, committed write | Publish first, copy later: a window where the only copy dies with its zone |
| Holders pull from the writer, same zone first | No object-store request on the data path; the writer's own copy counts | Bytes streamed inside the confirm call (a retry resends everything); the bucket as a staging area (keeps the bill the mode removes) |
| Holdings records per node, naming shards | Repair reads one record per dead node, rewritten at placement rate | A cluster-wide copy map |
| Reads only from holders | A GET of an absent object costs money and still fails | An object-store fallback |
| A state role of our own: ordered ranges of Raft groups | A catalog of ten million tenants is far beyond one Raft group's comfortable size; ordered ranges keep a listing on one group | An external store; key-hash partitions (a listing would ask every partition) |
| Opt-in per index, final at create | The quorum log's cost is paid only where asked; changing modes is a large unmeasured migration | A cluster-wide mode; reusing stock `index.remote_store.enabled` (its default would silently pick the less safe mode) |

Two of the [principles](../../principles.md) are traded knowingly for `ebs` indices: "requests to the object store are the bill" becomes "cross-zone bytes, state operations and disk are the bill", and "nodes own nothing" no longer holds.

## What it buys, in numbers

**Acknowledgements** (200 B records, closed loop; provisional, [quorum log measurements](../../specs/ebs-quorum-measure/RESULTS.md)):

| Log | Writers | Acks a second | p50 ms | p99 ms |
|---|---:|---:|---:|---:|
| Quorum, 2 ms round trip | 1 | 566 | 1.41 | 6.20 |
| Quorum, 2 ms round trip | 8 | 2,528 | 2.72 | 9.59 |
| Quorum, 2 ms round trip | 64 | 15,545 | 3.81 | 10.02 |
| Object store, 20 to 40 ms PUT, 100 ms window | 1 | 8 | 129.24 | 138.87 |
| Object store, same | 64 | 495 | 129.61 | 139.07 |

**Takeover**: a minute of writes at 8 writers (151,687 records) is closed and replayed in 0.63 to 0.79 s against 15.4 s from the object-store log; ten times the bytes take 2.8 to 3.1 s against 16.5 s.

**Refresh and visibility**: with the default visibility (`everywhere`, refreshes answered from the tail) the copy wait is invisible to clients below the tail's bound ([refresh gate results](../../specs/ebs-refresh-gate/RESULTS.md)). With `owner` visibility every refresh publishes, and the copies add 41 to 55 ms a commit.

**Copies**: merges, not refreshes, are most of what holders copy. Each byte ingested costs 2.3 to 9.3 bytes of copies, about 3.8 at the default merge policy for a 256 MiB shard ([merge copies results](../../specs/ebs-merge-copies/RESULTS.md)).

**Repair** after a zone loss: 5 to 6 s for a tiny `ebs` shard ([zone-loss results](../../specs/ebs-accept/RESULTS.md)). The repair walk itself, measured on `hybrid` copies read from the emulated bucket, took 12 to 20 s for 24 to 96 shards of 1 MiB and 33 s for 8 shards of about 48 MiB ([re-copy results](../../specs/ebs-recopy-time/RESULTS.md)); large `ebs` shards copied from peers are not measured yet.

**State role** (registers on `group`): a register swap's p99 is about 3 ms with no hop and 7 ms with a 1 ms hop, against 60 ms on the bucket emulator; one group takes about 1,450 writes a second at a 1 ms hop with batched appends (measured for the metadata move and recorded in its [decision record](../../adr/0908-ebs-metadata-and-membership-without-the-object-store.md)).

Not yet measured on real infrastructure: EBS fsync latency, read latency from holders against object-store ranged GETs, cross-zone read bytes per query, and repair time for large shards.
