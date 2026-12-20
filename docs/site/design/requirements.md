# From requirements to design

This service exists to run OpenSearch for a very large number of small tenants without a cluster of stateful servers. The design follows from six requirements. Each one rules out a familiar architecture, and what is left is the design. This page maps requirement to decision; the next four pages walk the decisions through the write path, the read path, and growth and failure.

## The requirements

| # | Requirement | Where it comes from |
|---|---|---|
| R1 | **The object store is the bill.** Every request to it costs money, so requests must scale with nodes and bytes, never with documents, indices or time. | The cost rules in [Principles](../../principles.md) |
| R2 | **Many tenants, few of them busy.** The design point is about 10 million tenants of about ten indices each, with about 100 distinct schemas across them. Almost every index is idle at any moment. | Recorded in the design notes behind idle writers and shared mappings |
| R3 | **Nodes own nothing.** Losing a node, or adding one, must move no durable state. There is no control plane and no leader. | [Principles](../../principles.md), the write-path rules |
| R4 | **Bounded memory.** One tenant's bulk, aggregation or slow client must not take memory from the others or kill the process. | Memory section of [Principles](../../principles.md) |
| R5 | **Fresh and fast reads.** A write should be searchable before a segment has been built for it, and a search should not wait through a long chain of dependent fetches. | The freshness and round-trip budgets in [Request budgets](../../request-budgets.md) |
| R6 | **Compatible with OpenSearch**, scoped to serverless: the same REST API, query DSL, mappings and responses. | [Compatibility](../../compatibility.md) |

## The decisions they force

```mermaid
flowchart LR
    R1[R1 requests are the bill] --> D1[one metered store path<br/>no LIST on hot paths]
    R1 --> D2[one write log per node<br/>one blob per segment]
    R2 --> D3[idle indices cost nothing<br/>hibernate, bucket, share schemas]
    R3 --> D4[compare-and-swap on blobs<br/>as the only fence]
    R3 --> D5[membership by leases<br/>placement by hashing]
    R4 --> D6[memory pools, reserve first<br/>stream everything]
    R5 --> D7[writers push recent writes<br/>readers search them in memory]
    R5 --> D8[announce ranges, fetch in one round]
    R6 --> D9[the engine decodes Lucene files<br/>REST layer replays recorded answers]
```

| Requirement | Decision | Why it, and not the usual answer | Page |
|---|---|---|---|
| R1 | Every call to the store goes through one crate, and every attempt, retries included, is counted. A LIST is priced like a PUT and must justify itself; keys are derived, not discovered. | A discovered key needs a LIST, and a LIST per index per interval is the kind of cost that scales with indices and with time. | [Cost and durability](cost-and-durability.md) |
| R1 | One write log per node, not per shard; one immutable blob per segment. | A log per shard makes the PUT count grow with shards. A node log makes it grow with nodes and with write windows. | [Write path](write-path.md) |
| R2 | An idle index makes zero requests: no timer, poll or backstop per index. Idle writers hibernate to free memory; mappings are shared by content. | At 100 million indices, one GET per index every five minutes is about $350,000 a month (the arithmetic in Principles). | [Growth and failure](growth-and-failure.md) |
| R3 | Fencing is a conditional create or a compare-and-swap on a blob. There is no lock, lease or leader election for correctness. | A paused or partitioned writer then cannot overwrite its successor even if it believes it is still the owner. | [Cost and durability](cost-and-durability.md) |
| R3 | Nodes learn the fleet from lease blobs and compute placement by rendezvous hashing, so every node derives the same owners with no coordinator. | A registry of what each node holds costs a PUT per shard acquired, which scales with shards held; that is the option the takeover design rejected. Hashing over the leases adds no stored state. | [Growth and failure](growth-and-failure.md) |
| R4 | Each node has a memory budget split into named pools. A component reserves before it allocates, and a refused reservation is a 429, never an out-of-memory. | Overload then degrades into refusals and slower clients, not crashes. | [Growth and failure](growth-and-failure.md) |
| R5 | A writer pushes what it has acknowledged to the readers of the shard; a reader searches it from a small in-memory segment beside the last commit. | Waiting for a published commit costs a refresh interval at best and PUTs for every publish. | [Read path](read-path.md) |
| R5 | A query announces every range it will read, and the page cache fetches them as one merged parallel batch. | Request count and round-trip depth are then set by batching, not by how many pages a query touches. | [Read path](read-path.md) |
| R6 | The engine is lucene-rust, which reads and writes Lucene's files; the REST layer is checked against answers recorded from stock OpenSearch. | Compatibility is claimed only for what a recorded answer or a named difference backs. | [Compatibility](../../compatibility.md) |

## What the design gives up

Each decision has a price, and the repository records it:

- **Blocking I/O and thread-per-request** instead of async: simple to meter and to bound, but capped at hundreds of in-flight requests a node, not tens of thousands. It is revisited if a measured workload needs more.
- **Eventual freshness, not read-your-writes.** The in-memory overlay is as fresh as its last finished build, and it is dropped when it cannot be trusted.
- **A write window adds latency** in exchange for one PUT covering every shard on the node. An index that cannot pay it can opt into [EBS mode](../ebs/index.md), which acknowledges on a quorum of node disks across zones and pays in cross-zone bytes and disks that own data instead.
- **Switches that stay off.** Node packs, commit staging, idle hibernation and warm copy each trade a cost for another, so each is a setting that is off until a measurement shows it wins. A new behaviour is on by default only when it costs nothing measured. [Settings reference](site:generated/settings.md) lists every default as the code declares it.

## How the claims are held

The rules above are not left to review. [Invariants](../../invariants.md) pins each to a test or a script, and [Request budgets](../../request-budgets.md) pins what each key path costs in requests and round trips so that a change which adds one fails a test. Measurements taken on an emulator or a local object store are marked provisional wherever they appear.
