# FAQ

## The basics

**What is this?** A serverless OpenSearch in Rust. Reader, writer and coordinator nodes are stateless and keep everything durable in an object store. See the [Overview](overview.md).

**Can I keep my OpenSearch client?** Yes, for the endpoints and parameters in scope. A difference is documented in [OpenSearch compatibility](../compatibility.md), and an unknown parameter fails with an explicit error instead of being ignored.

**What is out of scope?** Cluster administration a serverless deployment does not expose (shard allocation, reroute, decommission), and plugins not yet ported. [Plugin status](site:generated/plugins.md) says what is built and what its evidence records.

**Does it compute embeddings?** No. Send vectors with the documents and the same model's vectors with the query.

## Writes and reads

**Are writes searchable immediately?** Within about a refresh interval, through the in-memory overlay on readers, without waiting for a segment to be published. Pass `refresh=true` when a search must see the write. See [Writes, visibility and durability](concepts.md).

**Is an acknowledged write durable?** Yes. It is in the node write log in the object store before the acknowledgement.

**Why does my first search of an old index take longer?** The shard is cold: the node reads its register and commit and fetches the ranges the query needs. Warm searches read from the page cache.

**Why are wildcard index patterns refused?** At this scale a pattern would fan out over millions of indices. Use an alias.

**Can a write be acknowledged faster than the write window?** Yes, per index. An `ebs` index, or a `hybrid` one created with `index.serverless.write_log: quorum`, is acknowledged once a quorum of node disks across zones holds the write: a few milliseconds in the sandbox against about 130 ms. See [EBS mode at a glance](ebs/index.md).

## Cost and scale

**What does it cost to run?** Object-store requests are the bill. They scale with nodes and bytes, never with documents, indices or elapsed time per index, and an idle index makes zero. Every operation's budget is in [Request budgets](../request-budgets.md), and a test pins each count.

**How many tenants and indices?** The design point is about ten million tenants of about ten indices each. Nodes own no data, so adding or losing one moves nothing.

**Can I trust the numbers?** Numbers measured on an emulator or a local object store are provisional and marked so.

## Operating it

**How do I configure it?** Operational knobs are persisted cluster or index settings, changed through the settings API; environment variables are for bootstrap and node-local values only. See the [Settings reference](site:generated/settings.md) and [Environment variables](site:generated/environment.md).

**How do I split write and search load?** Run two pools with `OSS_ROLES=ingest` and `OSS_ROLES=search` behind one ingress ([Deployment](../deployment.md)).

**Do I need EBS volumes?** Only for `ebs` indices or the state role: each such node needs a disk that outlives its process, and the fleet three zones. See [Run EBS mode](ebs/guide.md).

**How do I stop a node safely?** Call the drain route in `preStop`, then let `SIGTERM` hand its shards back ([Deployment](../deployment.md)).
