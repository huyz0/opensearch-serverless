# Architecture

A stateless search service on object storage. Nodes hold caches, never durable state: the object store (S3, RustFS in tests, or a directory for a single-host node) is the only durable tier, for data and metadata. The blob formats are shared with the Java serverless shell so both can run against the same bucket during the migration.

The exception is opt-in: an index created with `index.serverless.storage.mode: ebs` keeps its acknowledged writes in a per-node quorum write log across three zones and its segments on node disks in at least two zones, and a cluster can move its registers (names, descriptors, leases, shard heads, commits) from the bucket to the built-in state role, a Raft group of registers. The default `hybrid` mode is unchanged. See [EBS mode design](site/ebs/design.md).

An opt-in [live branch deployment](how-to/live-branches.md) uses a dedicated
object prefix and a different physical layout for published state. Nodes
share the publication index in object storage. A child reads a fixed
revision and writes into its own prefix. The Java shell and direct-layout
tools must stay outside these prefixes.

## Crate map

Dependencies point downward only (`scripts/check-layering.py`): `oss-types`, `oss-mem`, `oss-testkit` (layer 0) ← `oss-blob`, `oss-format`, `oss-rest`, `oss-transport` (1, siblings) ← `oss-meta`, `oss-cluster`, `oss-doc`, `oss-quorum-log` (2, siblings) ← `oss-shard-engine` (3, the shard engine both index engines share), `oss-search` (3, the search half of a shard, whatever holds its files) ← `oss-reader`, `oss-writer`, `oss-janitor` (4, siblings that never depend on each other) ← `oss-coordinator` (5) ← `oss-node` (6) ← `oss-compat` (7). The graph below is generated from `cargo metadata` by `scripts/gen-crate-map.py`; dashed edges are optional (a role behind its Cargo feature). CI fails when it is stale.

<!-- crate-map:start -->
```mermaid
graph TD
    chunkjson
    oss-anomaly
    oss-blob --> oss-mem
    oss-blob --> oss-types
    oss-cluster --> oss-blob
    oss-cluster --> oss-format
    oss-cluster --> oss-transport
    oss-cluster --> oss-types
    oss-compat
    oss-coordinator --> oss-blob
    oss-coordinator --> oss-cluster
    oss-coordinator --> oss-doc
    oss-coordinator --> oss-format
    oss-coordinator --> oss-reader
    oss-coordinator --> oss-types
    oss-coordinator --> oss-writer
    oss-doc --> chunkjson
    oss-doc --> oss-ext
    oss-doc --> oss-rest
    oss-edge --> oss-mem
    oss-edge --> oss-x500
    oss-ext
    oss-ext-grpc --> oss-ext
    oss-ext-native --> oss-ext
    oss-ext-wasm --> oss-ext
    oss-format --> oss-types
    oss-janitor --> oss-blob
    oss-janitor --> oss-cluster
    oss-janitor --> oss-format
    oss-janitor --> oss-meta
    oss-janitor --> oss-types
    oss-mem
    oss-meta --> oss-blob
    oss-meta --> oss-format
    oss-ml
    oss-node --> oss-anomaly
    oss-node -.-> oss-blob
    oss-node -.-> oss-cluster
    oss-node -.-> oss-coordinator
    oss-node -.-> oss-doc
    oss-node -.-> oss-edge
    oss-node --> oss-ext
    oss-node -.-> oss-ext-grpc
    oss-node -.-> oss-ext-native
    oss-node -.-> oss-ext-wasm
    oss-node -.-> oss-format
    oss-node -.-> oss-janitor
    oss-node -.-> oss-mem
    oss-node -.-> oss-meta
    oss-node -.-> oss-ml
    oss-node --> oss-obs
    oss-node -.-> oss-query
    oss-node -.-> oss-quorum-log
    oss-node -.-> oss-reader
    oss-node -.-> oss-replication
    oss-node -.-> oss-rest
    oss-node -.-> oss-state
    oss-node -.-> oss-stock-allocation
    oss-node -.-> oss-stock-cluster-state
    oss-node -.-> oss-stock-coordination
    oss-node -.-> oss-stock-engine
    oss-node -.-> oss-stock-leader
    oss-node -.-> oss-stock-manager
    oss-node -.-> oss-stock-mapping
    oss-node -.-> oss-stock-metadata
    oss-node -.-> oss-stock-tls
    oss-node -.-> oss-stock-wire
    oss-node -.-> oss-transport
    oss-node --> oss-types
    oss-node -.-> oss-writer
    oss-node -.-> oss-xmldsig
    oss-obs
    oss-plugin-echo --> oss-ext
    oss-plugin-preferences --> oss-plugin-sdk
    oss-plugin-sdk --> oss-ext
    oss-plugin-sdk-echo --> oss-plugin-sdk
    oss-query
    oss-quorum-log
    oss-reader --> oss-blob
    oss-reader --> oss-cluster
    oss-reader --> oss-doc
    oss-reader --> oss-ext
    oss-reader --> oss-format
    oss-reader --> oss-mem
    oss-reader --> oss-search
    oss-reader --> oss-types
    oss-replication --> oss-blob
    oss-replication --> oss-format
    oss-rest --> chunkjson
    oss-rest --> oss-mem
    oss-rest --> oss-obs
    oss-search --> oss-blob
    oss-search --> oss-doc
    oss-search --> oss-ext
    oss-search --> oss-rest
    oss-search --> oss-types
    oss-shard-engine --> oss-doc
    oss-shard-engine --> oss-ext
    oss-state --> oss-blob
    oss-stock-allocation --> oss-stock-cluster-state
    oss-stock-allocation --> oss-stock-coordination
    oss-stock-allocation --> oss-stock-wire
    oss-stock-allocation --> oss-transport
    oss-stock-cluster-state --> oss-transport
    oss-stock-coordination --> oss-transport
    oss-stock-engine --> oss-doc
    oss-stock-engine --> oss-shard-engine
    oss-stock-engine --> oss-stock-wire
    oss-stock-engine --> oss-transport
    oss-stock-leader --> oss-stock-cluster-state
    oss-stock-leader --> oss-stock-coordination
    oss-stock-leader --> oss-stock-manager
    oss-stock-leader --> oss-stock-mapping
    oss-stock-leader --> oss-stock-metadata
    oss-stock-leader --> oss-stock-wire
    oss-stock-leader --> oss-transport
    oss-stock-manager --> oss-stock-cluster-state
    oss-stock-manager --> oss-stock-coordination
    oss-stock-manager --> oss-transport
    oss-stock-mapping --> oss-doc
    oss-stock-mapping --> oss-stock-cluster-state
    oss-stock-mapping --> oss-transport
    oss-stock-metadata --> oss-stock-cluster-state
    oss-stock-tls --> oss-obs
    oss-stock-tls --> oss-transport
    oss-stock-tls --> oss-x500
    oss-stock-wire --> oss-transport
    oss-testkit
    oss-transport --> oss-mem
    oss-transport --> oss-obs
    oss-types
    oss-writer --> chunkjson
    oss-writer --> oss-blob
    oss-writer --> oss-cluster
    oss-writer --> oss-doc
    oss-writer --> oss-ext
    oss-writer --> oss-format
    oss-writer --> oss-meta
    oss-writer --> oss-quorum-log
    oss-writer --> oss-rest
    oss-writer --> oss-shard-engine
    oss-writer --> oss-types
    oss-x500
    oss-xmldsig
```
<!-- crate-map:end -->

lucene-rust, the engine and the only sibling project used as code, comes in below the role crates as pinned git crates ([ADR 0002](adr/0002-runtime-dependencies.md)).

| Crate | Owns | README |
|---|---|---|
| `oss-types` | identifiers, value types | [crates/types](../crates/types/README.md) |
| `oss-mem` | memory budget, pools, buffer pool | [crates/mem](../crates/mem/README.md) |
| `oss-xmldsig` | a strict XML parser, exclusive canonicalisation and enveloped XML-DSig verification for SAML (standalone) | [crates/xmldsig](../crates/xmldsig/README.md) |
| `oss-anomaly` | the anomaly detection model: Random Cut Forest, thresholder, shingling, checkpoint | [crates/anomaly](../crates/anomaly/README.md) |
| `oss-ml` | the ML Commons plugin's model side: connector credential cipher now, model runners later (wraps `lucene-ml`) | [crates/ml](../crates/ml/README.md) |
| `oss-testkit` | test-only: counting allocator, peak-memory assertions | [crates/testkit](../crates/testkit/README.md) |
| `oss-blob` | S3 request kinds, the meter, the store | [crates/blob](../crates/blob/README.md) |
| `oss-format` | the Java shell's blob formats (segment blobs, node packs, commit descriptors) | [crates/format](../crates/format/README.md) |
| `oss-rest` | HTTP server, streaming bodies, routing | [crates/rest](../crates/rest/README.md) |
| `oss-meta` | names, index descriptors and tombstones on registers | [crates/meta](../crates/meta/README.md) |
| `oss-state` | the state role's replicated register store: Raft groups over ordered key ranges, sans-IO, with its simulation and linearizability checker | [crates/state](../crates/state/README.md) |
| `oss-quorum-log` | the replica of a node's quorum write log (EBS indices): segmented journal, seal floors, incarnation id | [crates/quorum-log](../crates/quorum-log/README.md) |
| `oss-transport` | OpenSearch's native transport wire, spoken with Java nodes | [crates/transport](../crates/transport/README.md) |
| `oss-stock-cluster-state` | stock OpenSearch's ClusterState and its 3.10.0 wire codec, full and diff, sans-IO, for stock-cluster mode ([ADR 0218](adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md)) | [crates/stock-cluster-state](../crates/stock-cluster-state/README.md) |
| `oss-stock-wire` | stock OpenSearch's shard-level transport messages (bulk, get, search, aggregations) at wire 3.10.0, for stock-cluster mode ([ADR 0218](adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md)) | [crates/stock-wire](../crates/stock-wire/README.md) |
| `oss-stock-coordination` | the Zen2 follower of a member, and the voting of an eligible one through durable stores: discovery, join, two-phase publication, fault-detection checks, pre-vote answers, sans-IO with its simulation, at wire 3.10.0, for stock-cluster mode ([ADR 0218](adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md)) | [crates/stock-coordination](../crates/stock-coordination/README.md) |
| `oss-stock-manager` | the cluster-manager side of Zen2 for a node with the `cluster_manager` role: vote collections and quorums, the election strategy, the whole `CoordinationState`, the persisted term and accepted state behind a trait, pre-voting, sans-IO at wire 3.10.0, for stock-cluster mode ([ADR 0225](adr/0225-a-rust-node-stands-for-stock-cluster-manager.md)) | [crates/stock-manager](../crates/stock-manager/README.md) |
| `oss-stock-mapping` | stock OpenSearch's mapping merge for put mapping (`MapperService.merge` with `MAPPING_UPDATE` as `MetadataMappingService` runs it), byte for byte with Java, unknown types refused by name, sans-IO at 3.10.0, for a Rust stock leader ([ADR 0228](adr/0228-the-rust-leader-merges-mappings-with-a-port-of-java-s-mapper.md)) | [crates/stock-mapping](../crates/stock-mapping/README.md) |
| `oss-stock-metadata` | stock OpenSearch's metadata services as pure executors (delete index now: `MetadataDeleteIndexService.deleteIndices`), the state Java builds before its reroute or its exception, sans-IO at 3.10.0, for a Rust stock leader ([ADR 0227](adr/0227-a-rust-node-leads-a-stock-cluster-with-no-java-manager.md)) | [crates/stock-metadata](../crates/stock-metadata/README.md) |
| `oss-stock-leader` | the work of an elected stock cluster manager: the queue of state-update tasks by priority and batching key, bounded, and the service that runs one batch at a time and hands its state to publication, sans-IO at 3.10.0, for a Rust node leading a stock cluster with no Java manager ([ADR 0227](adr/0227-a-rust-node-leads-a-stock-cluster-with-no-java-manager.md)) | [crates/stock-leader](../crates/stock-leader/README.md) |
| `oss-cluster` | fleet membership by node leases, placement computed from them, and document routing | [crates/cluster](../crates/cluster/README.md) |
| `oss-reader` | published-commit reads, page cache, overlay sources: the bucket half of a shard | [crates/reader](../crates/reader/README.md) |
| `oss-search` | the search half of a shard: DSL, mappings, aggregations, fetch and response over any `ShardKind` ([ADR 0218](adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md)) | [crates/search](../crates/search/README.md) |
| `oss-shard-engine` | one shard's index and delete as `InternalEngine` runs them (versions, sequence numbers, soft deletes, refresh, realtime get), shared by the serverless writer and the stock engine ([ADR 0218](adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md)) | [crates/shard-engine](../crates/shard-engine/README.md) |
| `oss-writer` | node write log, segment build and upload, publish, and merging a shard's small segments behind a setting ([ADR 0059](adr/0059-the-writer-merges-a-shards-small-segments.md)) | [crates/writer](../crates/writer/README.md) |
| `oss-stock-engine` | the stock index engine's pure parts, ported from OpenSearch 3.10.0: the translog in Java's file format, sequence numbers (stock family, [ADR 0218](adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md)) | [crates/stock-engine](../crates/stock-engine/README.md) |
| `oss-janitor` | the cleanup role: reclaim segment blobs no commit names, behind a dry run | [crates/janitor](../crates/janitor/README.md) |
| `oss-coordinator` | REST, routing, fan-out, reduce | [crates/coordinator](../crates/coordinator/README.md) |
| `oss-node` | process wiring, role selection | [crates/node](../crates/node/README.md) |
| `oss-compat` | OpenSearch compatibility suite | [crates/compat](../crates/compat/README.md) |

## Folder layout

```
crates/<name>/            one crate per concern
  Cargo.toml              [lints] workspace = true
  README.md               Owns / Depends on / Entry points
  AGENTS.md               the crate's local rules for agents
  port-map.tsv            each source file's Java origin, or why it is new
  src/lib.rs              crate doc, module list, re-exports only
  src/<concern>.rs        one concern per file, < 500 lines
  tests/                  integration tests against the in-process emulator
docs/
  principles.md           the rules
  architecture.md         this file
  roadmap.md              what is built in which order
  invariants.md           what must never break, linked to its tests
  specs/<feature>/        SPEC.md before the code, VERIFIED.md when done
  adr/                    decisions, one file each
  how-to/                 recipes for common changes
  mechanical-gates.md     what each check catches and cannot catch
scripts/                  gate.sh, bootstrap.sh, check-*.py
.agents/skills/           agent procedures (Claude Code reads them via .claude/skills)
```

## Write flow (target design)

1. A coordinator routes a bulk request to the writer holding each shard.
2. The writer appends the records to its **node** write log: one conditional-create PUT per log slot, covering every shard on the node. The write is acknowledged when that PUT succeeds.
3. The writer pushes the records to the readers serving those shards, so they are searchable before any segment exists.
4. On refresh, the writer builds segments and uploads each as **one immutable blob**, with the commit's metadata carried inside an upload it makes anyway.
5. The writer tells readers of the new commit directly. Readers never poll for it.

## Read flow (target design)

1. A coordinator parses the query and fans it out to readers holding the shards.
2. A reader opens the latest published commit it was told about: ranged GETs into segment blobs through the page cache, located from the blob's offset header without a LIST.
3. It searches the segments plus the pushed tail records, and returns shard results.
4. The coordinator reduces shard results into the response, reporting the requests the search cost.

These flows are the contract the Java shell already implements; the Rust roles are built against it in the order in [roadmap.md](roadmap.md).

## EBS-mode flow (`ebs` indices)

1. The writer appends to its node's quorum write log and acknowledges once its own replica and one of two peers in two other zones have fsynced the records.
2. At publish it keeps its own copy of the new files, holders in other zones pull and confirm theirs, and only then is the commit register swapped; no segment object goes to the bucket.
3. A reader reads ranges from its local copies, then from holders, same zone first; it never falls back to the bucket.
4. A lost holder's shards are copied again from survivors; a node leaving drains first.
