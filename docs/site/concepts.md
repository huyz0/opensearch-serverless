# Writes, visibility and durability

What a client can rely on after a write, and what is happening in the object store meanwhile. The mechanisms are in [The write path](design/write-path.md) and [The read path](design/read-path.md); this page is the contract.

## Durable when acknowledged

A write is acknowledged after one conditional-create PUT of its node's write log. From that point it survives the loss of the node: a successor fences the dead node's log epochs and replays the records that no published commit holds yet. No acknowledged write is lost, and a paused writer that wakes up finds its next log slot taken and is refused.

## Searchable without waiting for a segment

A segment is published only on refresh, as one immutable blob plus a compare-and-swap of the shard's commit register. Searches do not have to wait for that. The writer pushes each acknowledged record to the readers subscribed to the shard, and a reader searches it from a small in-memory segment beside the last commit. No request is made on the search path for this.

**What a client should rely on.** A plain write is visible within about a refresh interval, not at the instant of the answer: a search sent straight after a write can miss it, and a search sent straight after an index's first write can fail with `shard_behind_exception` while the shard opens, so retry. Pass `refresh=true` on the write when a following search must see it. This was checked on a single node with a directory store; the latency of the overlay is not a measured guarantee.

| Stage | What exists | Costs requests |
|---|---|---|
| Acknowledged | Record in the node's write log (durable) | One PUT per window, shared by every shard on the node |
| Pushed | Record in a reader's memory, searchable | None |
| Published | Immutable segment blob and a new commit register value | One blob and one swap per publish |

## Publishing is lazy

A shard's unpublished age is bounded (by default one second, or the index's refresh interval). Nothing publishes without something to publish, so an idle index makes no requests at all. Small segments are merged after a refresh so a commit lists a bounded number of segments.

## Updates and deletes

Indexing an existing id replaces the document. Updates and deletes by id follow the stock API. Writes to one shard are applied in sequence order, and the log keeps that order.

## Cold shards and idle nodes

A node holds caches, never durable state. The first search of a shard that no reader has open reads its register and commit, then the ranges the query needs, as one batch. That is slower than a warm search and is the price of an idle index costing nothing. [The read path](design/read-path.md) lists the round trips.

## Indices on node disks

An index created with `index.serverless.storage.mode: ebs` keeps the same contract with different numbers:

- **Durable when acknowledged**, on the writer's node disk and one of two peers in two other zones, after their fsync: milliseconds instead of a write window. It survives the loss of any one zone.
- **Searchable** as above, from the pushed tail.
- **Published** once the commit's files are on at least two nodes in two zones (`index.serverless.copies.min`), never in the bucket.
- **A cold search** reads ranges from the nodes that hold the files, same zone first. If none answers in 5 s the shard fails with a retryable 503.

See [EBS mode at a glance](ebs/index.md) for when to choose it.

## What to expect from a failure

- **A node dies:** its leases lapse or are revoked by a peer, and its shards are taken over from the object store. Acknowledged writes are replayed from the log.
- **A write is refused with 503:** no node with the ingest role was alive to own the shard. Retry.
- **Emulator and local-store numbers are provisional:** the repository marks them, and so does this site.
