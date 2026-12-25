# Stock shard lifecycle on a Rust node

## Serves

Milestone M2 of [ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md): a `hybrid` or `ebs` index lives on Rust nodes inside a stock cluster. The Java cluster manager assigns its shard copies to Rust nodes through its routing table; a Rust node must then tell the manager each copy started or failed, and answer the gateway allocator's questions about what copies and files it holds, in the bytes the manager reads. Part 1 is the wire codecs. Part 2 is the node wiring, in steps: 2a (this change) acts on each applied state for the copies assigned to the node and reports them; 2b opens them through the serverless writer and reader under the bucket lease fence and answers the gateway fetches. How a member hosts these copies was decided by two agreeing reviews and recorded as an amendment to ADR 0218 (option A of the hosting options: the Java manager places, the bucket lease is kept only as the write-log epoch register and takeover fence).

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

Not changed by part 1: no wiring into `oss-node`, no handler, no action registered on any node. A serverless `oss-node` build does not compile this crate, and no request count changes.

## Change (part 2a: the data plane acts on applied states)

`oss-node`'s stock member gains:

- `stock/committed.rs`: the last applied state and whether the member follows a manager, set by the coordination thread; `get()`, `wait_newer(version, deadline)` and `wait_change` for readers (the data plane here, the REST front later).
- `stock/data_plane/`: one thread that, for each state applied while following a manager, sets the copies the routing table assigns to this node against the copies held, as the Java's `IndicesClusterStateService` does: a copy assigned and not held is opened through the `Engine` port; a held copy no longer assigned here (or under another allocation id) is closed; a held replica made primary is promoted; an open copy the table shows initializing is reported `shard/started` to each manager in turn; a copy that could not be opened is closed and reported `shard/failure` (marked stale, `failed to create shard`, the engine's reason as the failure), again to a new manager, until the table drops its allocation id. A report not sent is sent with the next state, or a second later with the same one. Each copy's primary term is the index's term for the shard in the applied metadata.
- The shard actions (`Shards`) answer from the copies the data plane holds, served by the engine; `NoShards` stays for tests.
- `internal:index/shard/recovery/start_recovery` is refused by name: a hybrid or ebs copy opens from the bucket, never from a peer.
- The engine in this step is `NoBucket`: every copy assigned here fails with a reason naming the unset `serverless.node.store`, so a hybrid index placed on a Rust node goes red by name, not initializing forever.

Not changed by part 2a: no bucket, lease or object-store request on a member; a serverless node compiles none of it (`no-stock-tests`).

## Acceptance criteria

- AC-1: every row of `crates/stock-wire/tests/fixtures/shard-lifecycle.txt` (19 rows written by `ShardLifecycleRecordings.java` with the 3.10.0 classes and the server exception registry, each read back and rewritten by Java to the same bytes before it is recorded) decodes, consumes every byte and re-encodes to the same bytes. The rows cover: started entries with and without a parent task (a shard number and primary term past one byte) and with a primary term past 2^31; failed entries with no failure, with a Java failure and its cause, and with a stack-frameless failure; the one-shard requests of both gateway actions (with and without a data path and a parent task); both batch requests with two shards; started shards answers holding nothing, a primary, a copy with a replication checkpoint of two files, and a store exception; a started shards batch with a null shard; shard store answers empty and full (files with a hash, one longer than 2^31 bytes, commit user data, a retention lease); shard store batches with an empty listing and a null shard, and with a listing and an exception.
- AC-2: values built in Rust, not decoded (the answering node, checkpoint files and batch lists included, in the order the recorded Java maps iterated them), encode to the recorded bytes of every message a Rust node writes: the three started entries, the failed entry without a failure, the failed entry with `cluster_shard::failure`, the started shards answers holding nothing, a primary and a checkpoint, a started shards batch, and the empty shard store answer.
- AC-3: the shard started reports and the replica store listing a real three-node 3.10.0 cluster sent (`fixtures/stock-3.10.0/three-nodes`: 7 `shard/started` requests, 1 `shard/store/batch[n]` exchange) decode and re-encode byte for byte; every `shard/started` answer is an empty message; the store listing answers exactly the shards asked.
- AC-4: every proper prefix of every row is an error, and every single-byte change (all 256 values) of the first 64 bytes of each row decodes to a value or an error, never a panic. Every counted list (batch request shards, both batch answers' shards, snapshot files, commit user data, retention leases, a file's hash, checkpoint files) refuses a count past the bytes left having allocated under 64 KiB, and a count the bytes allow over bytes that do not decode having allocated under 64 KiB: nothing is reserved for a declared count.
- AC-5: `scripts/tree-checks.sh` passes, every new source file under 500 lines; clippy with the workspace lints is clean for `oss-stock-wire`.

- AC-6: a copy assigned to the member, initializing, is opened once and reported `shard/started` once to the state's manager, with the shard, its allocation id, the applied primary term for the shard and `after <recovery source>`; the same state again opens and reports nothing; the copy is then what the shard actions see as held; its started state owes nothing.
- AC-7: a copy the engine refuses is reported `shard/failure` once, marked stale, with the engine's reason as an id-68 failure; it is not held; the same state again does nothing; a new manager is told again; reassigned under a new allocation id it is opened afresh. With no bucket configured the reason names `serverless.node.store`.
- AC-8: a report the manager could not take is sent with the next state; with no manager in the state nothing is reported until one is; a held replica the table makes primary is promoted; a copy moved off the member is closed.
- AC-9: a peer recovery request is refused with an exception naming why; the applied-state slot wakes a waiter on a newer state and on a change of following, and answers at once once closed.
- AC-10: `scripts/tree-checks.sh` passes; clippy with the workspace lints is clean for `oss-node --all-features`.

## Test plan

- AC-1: `every_recorded_row_decodes_and_re_encodes` in `crates/stock-wire/tests/shard_lifecycle/main.rs`; field checks in `a_java_failure_reads_with_its_message_and_cause`, `gateway_requests_read_their_shards`, `a_batch_answer_carries_a_null_per_shard`, `store_answers_a_rust_node_writes_are_what_java_writes`.
- AC-2: `the_reports_a_rust_node_sends_are_what_java_writes`, `started_shard_answers_a_rust_node_writes_are_what_java_writes`, `a_batch_answer_carries_a_null_per_shard`, `store_answers_a_rust_node_writes_are_what_java_writes`.
- AC-3: `recorded_shard_started_reports_decode_and_are_answered_empty`, `recorded_store_listings_decode_and_answer_what_was_asked`, in `tests/shard_lifecycle/live.rs`.
- AC-4: `every_prefix_is_refused_and_no_byte_change_panics`; `a_declared_count_never_reserves_past_what_decodes` in `tests/shard_lifecycle_alloc.rs`, its own binary for the process-wide counting allocator; unit tests in `src/gateway/mod.rs` and `src/cluster_shard/mod.rs`.
- AC-5: the tree checks and clippy.
- AC-6: `an_assigned_primary_is_opened_and_reported_started_to_the_manager` in `crates/node/src/stock/data_plane/tests.rs`.
- AC-7: `a_refused_open_is_reported_failed_once_a_manager_and_forgotten_when_reassigned`, `no_bucket_fails_every_copy_by_name`.
- AC-8: `an_unsent_report_is_sent_with_the_next_state`, `with_no_manager_nothing_is_reported_until_one_is_elected`, `a_promoted_replica_and_a_moved_copy`.
- AC-9: `peer_recovery_is_refused_by_name`; `a_newer_state_wakes_a_waiter`, `following_and_closing_are_changes`, `an_empty_slot_waits_to_its_deadline` in `crates/node/src/stock/committed_tests.rs`.
- AC-10: the tree checks and clippy.
