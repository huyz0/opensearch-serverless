# oss-stock-wire

Stock OpenSearch's shard-level transport messages, so a Rust node in a stock cluster can take a bulk, a get or a search for a shard from a Java coordinator, and send them to a Java shard ([ADR 0218](../../docs/adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md). Sans-IO codecs at wire 3.10.0.

## Owns
The request and response bodies of the stock shard actions: `indices:data/write/bulk[s]` with its primary (`[p]`) and replica (`[r]`) phases, `indices:data/read/get[s]` and `indices:data/read/mget[shard][s]` (`bulk/`, `get/`); the search shard phases (`search/`); the aggregation results (`aggs/`); a shard copy's lifecycle: the `internal:cluster/shard/started` and `shard/failure` reports (`cluster_shard/`) and the gateway allocator's per-node fetches, `internal:gateway/local/started_shards[n]` and `internal:cluster/nodes/indices/shard/store[n]` with their batch forms (`gateway/`); peer recovery, `internal:index/shard/recovery/*` (`recovery/`), and the replicated syncs a primary sends its copies, `indices:admin/seq_no/{global_checkpoint_sync,retention_lease_sync,retention_lease_background_sync}` and `internal:index/seq_no/resync`, with the translog operations recovery and resync carry (`replication/`). Shared by them: `ShardId` and `Index`, `TimeValue`, generic values (`readGenericValue`), `DocValueFormat`, the replication suffixes, and the error that names a refused variant.

## Depends on
`oss-transport` for `StreamInput` and `StreamOutput` (`Input`, `Output`), task ids, exceptions and `WireError`; `crc32fast` for the checksum of each translog operation a recovery sends. Nothing else: no role crate, no blob store. Nothing depends on it yet; `oss-node` will, only under its `stock` feature.

## Entry points
`src/lib.rs`: `shard::{Index, ShardId}`, `common::TimeValue`, `GenericValue`, `DocValueFormat`, `actions` (shared suffixes), `error::Error`, and the modules `bulk`, `get`, `search`, `aggs`. Spec: [docs/specs/stock-shard-wire](../../docs/specs/stock-shard-wire/SPEC.md).
Shard lifecycle: `cluster_shard` and `gateway`; spec [docs/specs/stock-shard-lifecycle](../../docs/specs/stock-shard-lifecycle/SPEC.md).
Peer recovery and replicated syncs: `recovery` and `replication`; spec [docs/specs/stock-shard-wire-recovery](../../docs/specs/stock-shard-wire-recovery/SPEC.md).
Aggregation results: `aggs::InternalAggregations::{read, write}` and the results under it; spec [docs/specs/stock-shard-wire-aggs](../../docs/specs/stock-shard-wire-aggs/SPEC.md).
