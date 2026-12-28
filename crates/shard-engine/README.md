# oss-shard-engine

One shard's index and delete as OpenSearch's `InternalEngine` runs them, over a Lucene directory: shared by the serverless writer and the stock engine ([ADR 0218](../../docs/adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md), section 8, and the [stock local engine spec](../../docs/specs/stock-local-engine/SPEC.md)).

## Owns
Versions and version conflicts (`VersionType`, `plan`), the live version map, sequence numbers and soft deletes, the delete tombstone, refresh and the commit user data Java's engine requires, realtime get, merges behind a node gate, k-NN and context-aware (partitioned) shards, percolator checks, and applying a recovered operation with its own sequence identity (`Shard::apply_recovered`).

## Depends on
`oss-doc` (the Lucene documents OpenSearch writes), `oss-ext` (analyzers) and lucene-rust. Never a serverless or stock crate: the serverless writer adds the bucket's pruning digest and write-log replay over it (`oss_writer::index`), the stock engine a local translog (`oss-stock-engine`).

## Entry points
`src/lib.rs`; `Shard`, `VersionMap`, `plan`, `scan_live`, `Recovered`.
