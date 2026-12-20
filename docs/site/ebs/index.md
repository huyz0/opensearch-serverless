# EBS mode at a glance

EBS mode keeps an index's acknowledged writes and its segments on node disks (an EBS volume, or any disk that outlives the process) in at least two zones, instead of in the object store. It is opt-in for each index: the default `hybrid` mode, where the object store keeps every write, does not change. A cluster can also run every index in EBS mode and keep its metadata on the built-in state role.

## What changes for an `ebs` index

| Job | `hybrid` (default) | `ebs` |
|---|---|---|
| An acknowledged write is durable in | The node's write log in the object store: one conditional PUT per 100 ms window | The node's quorum write log: the writer's own disk plus one of two peers in two other zones |
| Published segments live in | Immutable blobs in the object store | The writer's disk and at least one holder in another zone (two copies in two zones by default); no segment object in the bucket |
| A commit publishes after | Its blob is uploaded | Its copies are confirmed |
| A cold search reads | Ranged GETs from the object store | Ranged reads from holders over the transport, same zone first |
| Losing a node | Nothing to move: the bucket holds everything | Its copies are copied again from survivors |
| The bill is | Object-store requests | Cross-zone bytes, disk capacity and IOPS |

Everything else is the same: read and write separation, rendezvous placement, compare-and-swap fencing of shard heads and commits, the REST API and the query engine.

## Why choose it

Measured in the sandbox under emulated latency (provisional, see [EBS mode design](design.md#what-it-buys-in-numbers)):

- **Acknowledgement latency** drops from about 130 ms p50 (a 100 ms window plus a PUT) to 1.4 to 4 ms p50 at a 2 ms cross-zone round trip, and one writer acknowledges hundreds of writes a second instead of about 8.
- **Takeover** of a crashed writer replays a minute of writes in under 0.8 s instead of about 15 s.

## What it costs

- **Bytes, not requests.** The quorum log sends each record to two peers in other zones, and holders copy every published segment byte (merges included) across a zone. A node writing small records costs less than its object-store log's PUTs; past roughly 0.4 to 1.2 MB/s of record bytes a node it costs more, in proportion. The worked example is in [What an EBS-mode node costs](../../ebs-cost.md).
- **Storage.** Two copies on block storage cost several times one copy in an object store.
- **Nodes own data.** Removing a node means draining it first, and losing a zone means copying its data again. The design's "nodes own nothing" rule is traded away for these indices on purpose.

## When to use which

| Use | When |
|---|---|
| `hybrid` | The default: the long tail of tenants, cold or idle indices, large data at rest, byte-heavy ingest |
| `hybrid` with `index.serverless.write_log: quorum` | Millisecond acknowledgements while the bucket still keeps every published segment: pays only the log's cross-zone bytes |
| `ebs` | Latency-sensitive indices with many small writes, where a fast takeover matters |
| Every index `ebs` (`serverless.state.profile: ebs`) | A deployment that keeps index metadata, shard heads, commits and node leases off the object store |

## Read next

1. [EBS mode design](design.md): how writes, copies, reads and metadata work, and why.
2. [Run EBS mode](guide.md): node, cluster and index configuration, step by step.
3. [EBS settings](settings.md): every setting, its scope and its default.
4. [Failures and limits](failures.md): what each failure does, what is exposed, what is not built.
