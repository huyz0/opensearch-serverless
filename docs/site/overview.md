# Overview and goals

A Rust serverless OpenSearch: stateless reader, writer and coordinator nodes over object storage, where S3 is the only durable tier and every S3 request is counted. It is built as a strangler beside the Java serverless shell (`huyz0/OpenSearch`, branch `feature/serverlessshell`) and shares the shell's blob formats, so the two run against the same bucket while roles move to Rust one at a time ([ADR 0001](../adr/0001-strangler-and-crate-layout.md)).

## What it is for

| Goal | What the repository says | Read |
|---|---|---|
| **Compatibility** | The same REST API, query DSL, mappings and responses as OpenSearch, scoped to the serverless capability. A difference is documented; an unknown parameter fails explicitly. | [OpenSearch compatibility](../compatibility.md), [Plugin status](site:generated/plugins.md) |
| **S3 API cost** | Requests scale with nodes and bytes, never with documents, indices or elapsed time per index. A LIST is priced like a PUT. Every request goes through one metered store, and a test asserts the count for each operation. An idle index makes zero requests. | [Principles](../principles.md#cost-s3-requests-are-the-bill), [Request budgets](../request-budgets.md) |
| **Latency and freshness** | A write is searchable before any segment exists: the writer pushes recent records to readers, which search them through a small in-memory overlay beside the commit. Reads are ranged GETs into immutable segment blobs through a page cache; there is no data-dependent chain of fetches on a search path. | [Architecture](../architecture.md), [ADR 0018](../adr/0018-tail-overlay-in-the-reader.md), [ADR 0035](../adr/0035-the-tail-overlay-is-on-by-default.md) |
| **Scale** | The design point in the ADRs is about 10M tenants of about ten indices each, with about 100 distinct schemas across them. Nodes own no data, so adding or losing one moves no durable state. Memory is bounded: every component reserves before it allocates. | [ADR 0054](../adr/0054-parsed-mappings-are-shared-by-content.md), [ADR 0027](../adr/0027-hibernating-idle-writers.md), [ADR 0004](../adr/0004-bounded-memory-and-streaming.md) |
| **Traceable port** | Each Rust module names the Java it ports, or says why it is new. | [Porting from the Java](../porting.md) |

lucene-rust is the search engine and the only sibling project used as code; hsearch and pstore are references ([ADR 0002](../adr/0002-runtime-dependencies.md)).

## The rules that shape everything

- **Specify before building.** A feature starts as `docs/specs/<feature>/SPEC.md` with checkable acceptance criteria, and ends with a `VERIFIED.md` that names the test or command for each one, or says `NOT-RUN` and why. [The spec process](../specs/README.md); [what each spec records](site:generated/specs.md).
- **A new behaviour is a setting.** On by default only when measured with no downside. [Settings reference](site:generated/settings.md).
- **Numbers from an emulator or RustFS are provisional.** The repository marks them so; this site does not restate a measurement without linking the record that holds it.

## Where it stands

The roadmap carries the status: its parity-plan table counts tasks done, built and left against the specs' evidence, with the open items beside each row. Read it there, with its date, rather than from a summary: [Roadmap and status](../roadmap.md). Per plugin, the generated [Plugin status](site:generated/plugins.md) page lists what each spec records as verified and as not run.

## Map of this site

1. **Architecture**: the [crate map and flows](../architecture.md), and an [architecture map](architecture-map.md) pointing from each topic (the node write log, packs, buckets, takeover, the tail overlay) to its decision and specs.
2. **Compatibility**: endpoint-level matches, differences and refusals, and the per-plugin status.
3. **Decisions**: the [ADR process](../adr/README.md) and a generated [status index](site:generated/adrs.md).
4. **Operations**: [roles and ingress](../deployment.md), the generated [settings](site:generated/settings.md) and [environment variables](site:generated/environment.md).
5. **Contributing**: [orientation](../../AGENTS.md), [CI](../ci.md), the [mechanical gates](../mechanical-gates.md), the how-to guides and the skills.
6. **Specs**: every spec and its evidence.
