# Stock shard lifecycle on a Rust node

## Serves

Milestone M2 of [ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md): a `hybrid` or `ebs` index lives on Rust nodes inside a stock cluster. The Java cluster manager assigns its shard copies to Rust nodes through its routing table; a Rust node must then tell the manager each copy started or failed, and answer the gateway allocator's questions about what copies and files it holds, in the bytes the manager reads. This spec covers the wire codecs (part 1); the node wiring (part 2) is added to this spec, with its own criteria, once the placement attributes and the stock catalog it reads have merged.

## Change (part 1: codecs)

`crates/stock-wire` gains two module directories at wire 3.10.0 (`WireVersion::SHELL`), each request and its answer read and written:

| Action | Request | Answer |
|---|---|---|
| `internal:cluster/shard/started` | `StartedShardEntry` | `TransportResponse.Empty` (no bytes) |
| `internal:cluster/shard/failure` | `FailedShardEntry` (nullable failure) | `TransportResponse.Empty` |
| `internal:gateway/local/started_shards[n]` | `NodeRequest` (shard, data path) | `NodeGatewayStartedShards` |
| `internal:gateway/local/started_shards_batch[n]` | `NodeRequest` (map of shard to `ShardAttributes`) | `NodeGatewayStartedShardsBatch` (a nullable answer a shard) |
| `internal:cluster/nodes/indices/shard/store[n]` | `NodeRequest` (shard, data path) | `NodeStoreFilesMetadata` |
| `internal:cluster/nodes/indices/shard/store/batch[n]` | `NodeRequest` (map) | `NodeStoreFilesMetadataBatch` (files and a nullable exception a shard) |

with what they carry: `GatewayStartedShard`, `ReplicationCheckpoint` (with its file map), `StoreFilesMetadata`, `Store.MetadataSnapshot`, `StoreFileMetadata` and `RetentionLease`. The batch forms are needed: 3.10.0 turns `cluster.allocator.existing_shards_allocator.batch_enabled` on by default, so a manager whose nodes are all past 2.14 sends only them. A Rust node reports a failure as a plain `OpenSearchException` (registry id 68) with its message, no cause and no stack frames (`cluster_shard::failure`).

Not changed: no wiring into `oss-node`, no handler, no action registered on any node. A serverless `oss-node` build does not compile this crate, and no request count changes.

## Acceptance criteria

- AC-1: every row of `crates/stock-wire/tests/fixtures/shard-lifecycle.txt` (19 rows written by `ShardLifecycleRecordings.java` with the 3.10.0 classes and the server exception registry, each read back and rewritten by Java to the same bytes before it is recorded) decodes, consumes every byte and re-encodes to the same bytes. The rows cover: started entries with and without a parent task (a shard number and primary term past one byte) and with a primary term past 2^31; failed entries with no failure, with a Java failure and its cause, and with a stack-frameless failure; the one-shard requests of both gateway actions (with and without a data path and a parent task); both batch requests with two shards; started shards answers holding nothing, a primary, a copy with a replication checkpoint of two files, and a store exception; a started shards batch with a null shard; shard store answers empty and full (files with a hash, one longer than 2^31 bytes, commit user data, a retention lease); shard store batches with an empty listing and a null shard, and with a listing and an exception.
- AC-2: values built in Rust, not decoded (the answering node, checkpoint files and batch lists included, in the order the recorded Java maps iterated them), encode to the recorded bytes of every message a Rust node writes: the three started entries, the failed entry without a failure, the failed entry with `cluster_shard::failure`, the started shards answers holding nothing, a primary and a checkpoint, a started shards batch, and the empty shard store answer.
- AC-3: the shard started reports and the replica store listing a real three-node 3.10.0 cluster sent (`fixtures/stock-3.10.0/three-nodes`: 7 `shard/started` requests, 1 `shard/store/batch[n]` exchange) decode and re-encode byte for byte; every `shard/started` answer is an empty message; the store listing answers exactly the shards asked.
- AC-4: every proper prefix of every row is an error, and every single-byte change (all 256 values) of the first 64 bytes of each row decodes to a value or an error, never a panic. Every counted list (batch request shards, both batch answers' shards, snapshot files, commit user data, retention leases, a file's hash, checkpoint files) refuses a count past the bytes left having allocated under 64 KiB, and a count the bytes allow over bytes that do not decode having allocated under 64 KiB: nothing is reserved for a declared count.
- AC-5: `scripts/tree-checks.sh` passes, every new source file under 500 lines; clippy with the workspace lints is clean for `oss-stock-wire`.

## Test plan

- AC-1: `every_recorded_row_decodes_and_re_encodes` in `crates/stock-wire/tests/shard_lifecycle/main.rs`; field checks in `a_java_failure_reads_with_its_message_and_cause`, `gateway_requests_read_their_shards`, `a_batch_answer_carries_a_null_per_shard`, `store_answers_a_rust_node_writes_are_what_java_writes`.
- AC-2: `the_reports_a_rust_node_sends_are_what_java_writes`, `started_shard_answers_a_rust_node_writes_are_what_java_writes`, `a_batch_answer_carries_a_null_per_shard`, `store_answers_a_rust_node_writes_are_what_java_writes`.
- AC-3: `recorded_shard_started_reports_decode_and_are_answered_empty`, `recorded_store_listings_decode_and_answer_what_was_asked`, in `tests/shard_lifecycle/live.rs`.
- AC-4: `every_prefix_is_refused_and_no_byte_change_panics`; `a_declared_count_never_reserves_past_what_decodes` in `tests/shard_lifecycle_alloc.rs`, its own binary for the process-wide counting allocator; unit tests in `src/gateway/mod.rs` and `src/cluster_shard/mod.rs`.
- AC-5: the tree checks and clippy.
