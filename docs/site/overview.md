# Overview

A Rust serverless OpenSearch: stateless reader, writer and coordinator nodes over object storage, where the object store is the only durable tier and every request to it is counted. A node holds caches, never durable state, so adding or losing one moves no data.

## What it is for

| Goal | What the repository says | Read |
|---|---|---|
| **Compatibility** | The same REST API, query DSL, mappings and responses as OpenSearch, scoped to the serverless capability. A difference is documented; an unknown parameter fails explicitly. | [OpenSearch compatibility](../compatibility.md), [Plugin status](site:generated/plugins.md) |
| **Object-store cost** | Requests scale with nodes and bytes, never with documents, indices or elapsed time per index. A LIST is priced like a PUT. Every request goes through one metered store, and a test asserts the count for each operation. An idle index makes zero requests. | [Cost and durability](design/cost-and-durability.md), [Request budgets](../request-budgets.md) |
| **Latency and freshness** | A write is searchable before any segment exists: the writer pushes recent records to readers, which search them through a small in-memory overlay beside the commit. Reads are ranged GETs into immutable segment blobs through a page cache, announced up front and fetched as one batch. | [The read path](design/read-path.md) |
| **Scale** | The design point is about 10 million tenants of about ten indices each, with about 100 distinct schemas across them. Nodes own no data. Memory is bounded: every component reserves before it allocates. | [Growth and failure](design/growth-and-failure.md) |

lucene-rust is the search engine, and the only sibling project used as code.

## How to read the design

The five pages under *Design* go from requirement to decision to how the design meets it, in this order:

1. [From requirements to design](design/requirements.md): the six requirements, the decision each one forces, and what the design gives up.
2. [Cost and durability](design/cost-and-durability.md): one metered door to the store, blocking I/O, compare-and-swap as the only fence, immutable blobs and node packs.
3. [The write path](design/write-path.md): one log per node, fencing, segments, commits and push.
4. [The read path](design/read-path.md): opening a shard, round trips, the tail overlay, fairness and joining readers.
5. [Growth and failure](design/growth-and-failure.md): leases and placement, takeover of a dead node's shards, idle indices, memory pools and tenant budgets.

The [crate map](../architecture.md) shows how the code is layered.

## The rules that shape everything

- **Specify before building.** A feature starts as `docs/specs/<feature>/SPEC.md` with checkable acceptance criteria, and ends with a `VERIFIED.md` that names the test or command for each one, or says `NOT-RUN` and why. [What each spec records](site:generated/specs.md).
- **A new behaviour is a setting.** On by default only when measured with no downside. [Settings reference](site:generated/settings.md).
- **Numbers from an emulator or a local object store are provisional.** The repository marks them so; this site does not restate a measurement without saying where it came from.

## Where each part is described

| You want | Go to |
|---|---|
| What is built, per plugin, and what is verified | [Plugin status](site:generated/plugins.md) |
| How the system is deployed and configured | [Deployment](../deployment.md), [Settings](site:generated/settings.md), [Environment variables](site:generated/environment.md) |
| What a key path costs in requests and round trips | [Request budgets](../request-budgets.md) |
| The rules a contributor follows and the gates that check them | [Orientation](../../AGENTS.md), [Principles](../principles.md), [Mechanical gates](../mechanical-gates.md), [CI](../ci.md) |
