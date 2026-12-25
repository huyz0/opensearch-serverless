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
- `stock/data_plane/`: one thread that, for each state applied while the member follows the manager that state names (a state kept from an earlier manager waits for the new one's), sets the copies the routing table assigns to this node against the copies held, as the Java's `IndicesClusterStateService` does:
  - a held copy no longer assigned here, or assigned under another allocation id, is closed (dropped from what the shard actions see first);
  - a copy assigned here, initializing and not held, is opened through the `Engine` port; one the table shows active but not held is failed with the Java's `failMissingShards` message, never opened;
  - the target of a relocation onto this node (the source's `relocating_node_id` and `relocation_id`, as the wire carries it) is failed by name: a hybrid or ebs copy does not move by peer recovery;
  - a held replica made primary is promoted; a held primary made replica is failed (`failed updating shard routing entry`); a held copy takes the applied primary term;
  - an open copy the table shows initializing is reported `shard/started` with every new state, as the Java resends it (the manager answers a started report before acting on it);
  - a copy that could not be opened is reported `shard/failure` (`failed to create shard`, marked stale, primary term 0 as `localShardFailed` sends, the engine's reason as an id-68 failure), again with every new state, until the table drops its allocation id.
  A state whose reports could not all be sent is planned again a second later. Stopping, a report gives up and no further step starts; every copy held is closed. Each copy's primary term is the index's term for the shard in the applied metadata.
- The shard actions (`Shards`) answer from the copies the data plane holds, served by the engine; `NoShards` stays for tests.
- `internal:index/shard/recovery/start_recovery` is refused by name: a hybrid or ebs copy opens from the bucket, never from a peer.
- The engine in this step is `NoBucket`: a member opens no object store yet and advertises no data role, so the manager places no copy on it; a copy placed anyway fails by name, and after the manager's `index.allocation.max_retries` failed allocations it stays unassigned with that reason.

Not changed by part 2a: no bucket, lease or object-store request on a member; a serverless node compiles none of it (`no-stock-tests`).

## Change (part 2b-1: index metadata projected from the applied state)

The serverless writer and reader read an index's descriptor from the catalog registers (`indices/<name>`), whose home is pluggable (`MetaRegisters::catalog_in`). On a member that home is `stock/data_plane/projection.rs`, a read-only `StateStore` serving, for each serverless index of the last applied state, the `IndexRecord` its catalog view describes: the stock uuid, shard count, mapping, mapping and settings versions, creation date and version, the stock settings flat, and the index's `index.serverless.*` record without `index.serverless.split.*`; `ebs` indices in the ebs record format. Decided by three reviews (two for, one for mirroring into the bucket, which had not seen the seam): one source of truth, no catalog request to the bucket, no name collision there.

- The routing shard count stock routes ids by (`IndexMetadata.routing_num_shards`, a field, not a setting) is written under `index.number_of_routing_shards` and `index.serverless.routing.shards` for an index of more than one shard, as a serverless create does; otherwise the engines would route by the shard count and disagree with the manager.
- A closed stock index carries `index.serverless.closed: true`.
- The catalog home also holds the change stripes: each projected name whose descriptor is rewritten or dropped is recorded in its stripe (epoch 0, the last 256 changes kept), so an index cache reads the descriptor again; with no stripe the cache would trust a stale descriptor forever.
- A descriptor is rebuilt only when what it is built from moves (uuid, mapping and settings versions, settings record, open, shard and routing counts), into a buffer sized to it; an unchanged state allocates nothing per index.
- A register's generation moves when its bytes change, from one counter seeded from the wall clock in microseconds, so within a process it never repeats, across a delete and a re-create of the name included, and a later process starts above an earlier one; an unchanged index keeps its generation. Applies run one at a time.
- `index.version.created` is carried as the creating version id; a serverless create writes 0. Only the index GET reads it.
- Writes being refused, a writer's dynamic mapping growth fails on a member until mapping updates go through the manager (slice M2-D).
- Every write (`swap`, `create`, `delete`) is refused with `BlobError::Denied`, which callers do not retry: a writer's mapping growth or a split fails at once rather than changing metadata behind the manager.
- An index whose settings record could not be read is left out, named, so no copy of it opens.
- The listing pages over the projected keys in memory.

The engine that reads it comes in a later step; until then the projection is built only by its tests.

## Change (part 2b-2: the member's bucket and lease fence)

A member that serves a storage mode (`serverless.node.stock_storage`) also reads the serverless node configuration its writers commit with, from the same node settings, under the member's `node.name` (required for such a member), so a restarted member takes up the write-log epochs its last process left in the lease and the members index does not grow with each start: the object store (`serverless.node.store` and its keys, node-local bootstrap values, no new key) and the lease timing. What a member does not run is refused by name: a branch, the state group, the quorum log (`ebs` opens in a later step), shared buckets, local copies, the copy gate, a separate advertised address. The base is the stock members' own: their leases name no serverless role, so no serverless node routes to them, and it must not be shared with a serverless fleet. A member serving no mode reads no store and makes no object-store request, as before.

`stock/data_plane/bucket.rs` opens the store and builds, with boot's own builders (their visibility widened, `boot::start` untouched): the register homes with the catalog in the projection and the leases and shard heads in the store, the lease membership, the epochs an earlier process left (one read), the shard head store, the node write log, its `LeaseKeeper` and committer. It enrols the lease (one write) under the member's name, the stock ephemeral id and the transport address. A stopped member does not release its lease: it lapses within a lifetime, and the next process of the same name inherits its epochs. No heartbeat, placement, hand-off, fleet refresh or dead-log pass runs; liveness for a head is read from the owner's lease when asked.

`stock/data_plane/fence.rs` renews the lease at its own pace (a third of its lifetime, one write) only while the member follows a manager, the state applied is that manager's, and it lists the member. When that stops holding (manager lost, or removed from the applied nodes) the member stops renewing and lets go of every shard it writes, once; so does a renewal that finds the lease revoked or lapsed, and stopping. The lease then lapses within a lifetime, and a successor can take the heads. A member cut off from its manager keeps renewing until its fault detection drops the leader, so a takeover waits that long plus a lifetime: slower, never unsafe. The engine step must complete the fence: a real releaser that lets go off the renewal thread (as `renew::fence` does), `renew::stand_for_lease` on the writer role so a writer stops once its lease lapsed, and no epoch-opening lease write (`LeaseKeeper` records an epoch by writing the lease) while the fence does not hold. Cost: one lease write per serving member per third of the lease lifetime (20 s by default), none on a member serving no mode.

## Change (part 2b-3a: what the stock engine calls on the serverless writer)

Three serverless entry points the stock engine needs, with no change to what a serverless node does:

- `WriterRole::close_shard(uuid, shard)` (`crates/node/src/writer/close.rs`): publishes what the shard holds, lets go of it and gives its head back, so the copy's successor takes it at once with every acknowledged write in the commit it opens. A shard whose publish fails is let go of with its head kept; its writes stay in the log a successor replays after this node's lease is revoked or lapses. Cost: the publish a hibernation makes, plus one head write.
- `BulkHandler::apply_bulk` and `GetHandler::answer`: the transport handlers' logic, callable with a decoded request; the handlers now decode, call them and encode.

## Acceptance criteria

- AC-1: every row of `crates/stock-wire/tests/fixtures/shard-lifecycle.txt` (19 rows written by `ShardLifecycleRecordings.java` with the 3.10.0 classes and the server exception registry, each read back and rewritten by Java to the same bytes before it is recorded) decodes, consumes every byte and re-encodes to the same bytes. The rows cover: started entries with and without a parent task (a shard number and primary term past one byte) and with a primary term past 2^31; failed entries with no failure, with a Java failure and its cause, and with a stack-frameless failure; the one-shard requests of both gateway actions (with and without a data path and a parent task); both batch requests with two shards; started shards answers holding nothing, a primary, a copy with a replication checkpoint of two files, and a store exception; a started shards batch with a null shard; shard store answers empty and full (files with a hash, one longer than 2^31 bytes, commit user data, a retention lease); shard store batches with an empty listing and a null shard, and with a listing and an exception.
- AC-2: values built in Rust, not decoded (the answering node, checkpoint files and batch lists included, in the order the recorded Java maps iterated them), encode to the recorded bytes of every message a Rust node writes: the three started entries, the failed entry without a failure, the failed entry with `cluster_shard::failure`, the started shards answers holding nothing, a primary and a checkpoint, a started shards batch, and the empty shard store answer.
- AC-3: the shard started reports and the replica store listing a real three-node 3.10.0 cluster sent (`fixtures/stock-3.10.0/three-nodes`: 7 `shard/started` requests, 1 `shard/store/batch[n]` exchange) decode and re-encode byte for byte; every `shard/started` answer is an empty message; the store listing answers exactly the shards asked.
- AC-4: every proper prefix of every row is an error, and every single-byte change (all 256 values) of the first 64 bytes of each row decodes to a value or an error, never a panic. Every counted list (batch request shards, both batch answers' shards, snapshot files, commit user data, retention leases, a file's hash, checkpoint files) refuses a count past the bytes left having allocated under 64 KiB, and a count the bytes allow over bytes that do not decode having allocated under 64 KiB: nothing is reserved for a declared count.
- AC-5: `scripts/tree-checks.sh` passes, every new source file under 500 lines; clippy with the workspace lints is clean for `oss-stock-wire`.

- AC-6: a copy assigned to the member, initializing, is opened once and reported `shard/started` to the state's manager, with the shard, its allocation id, the applied primary term and `after <recovery source>`; the same state again reports nothing; a newer state still showing it initializing reports it again without reopening; the copy is what the shard actions see as held; a term the table raises is taken.
- AC-7: a copy the engine refuses is reported `shard/failure`, marked stale, primary term 0, with the engine's reason as an id-68 failure; it is not held; the same state again does nothing; a newer state still holding its allocation id reports it again, never reopening it; reassigned under a new allocation id it is opened afresh. The `NoBucket` engine's reason says the member opens no object store.
- AC-8: a report the manager could not take is owed until sent; with no manager nothing is reported until one is; a held replica made primary is promoted and a refused promotion is failed as an update; a held primary made replica is failed; a copy moved off the member is closed; an active copy not held is failed with the Java's missing-shard message without an engine call; a relocation onto the member is failed by name.
- AC-9: a peer recovery request is refused with an exception naming why; the applied-state slot wakes a waiter on a newer state and on a change of leader, and answers at once once closed; the thread does nothing while the member follows no manager or another one, retries an unsent report, and closes its copies when stopped.
- AC-11: a marked index's projected register parses as an index descriptor (the writer's and reader's parse) with the stock uuid, shard count, versions, mapping (which the writer's mapping parse accepts) and settings, the storage mode among them, no bucket and no unit layout, in the plain format for `hybrid` and the ebs format for `ebs`; split settings are left out.
- AC-12: an unchanged index keeps its generation; a settings change moves it; a deleted index's register is gone; the name re-created under a new uuid gets a higher generation; every write is refused with `Denied` and changes nothing; an index whose record failed is named and not served; a listing visits the projected keys with their stored length, honours its prefix, start key and page size; a buffer too small is an argument error.
- AC-13: an index of three shards routed by 96 routing shards carries 96 under both routing keys, one of one shard neither; a closed index carries the closed flag and reopened does not; every descriptor written or dropped moves its change stripe and names the index, an unchanged state moves none, a stripe keeps the last 256 changes; a later projection's first generation is above an earlier one's.
- AC-14: a member serving a mode reads the object store from its node settings under its `node.name`, is refused without a name, and with no store set is refused naming the missing key; a branch, shared buckets, local copies or an advertised address are refused by name; a member serving none reads no store. Its bucket enrols one lease naming the stock ephemeral id, the transport address and no serverless role, and writes nothing else but the members index; an earlier process's epochs are kept in the lease and the next one taken; the lease renews only once its period is due.
- AC-15: the lease is renewed only while the member follows a manager whose applied state lists it; losing the manager or being dropped from the state lets go of the shards once and stops the renewals, which resume once listed again; a revoked lease lets go; stopping lets go. A started member serving a mode has its lease in the store under its name, with the stock ephemeral id and the address it listens on.
- AC-16: a shard closed on purpose is no longer held, its head names no owner at the same term, and another node with the first node's lease still live takes it and continues after both writes; closing a shard not held does nothing. The forwarded bulk and get handlers answer as before.
- AC-10: `scripts/tree-checks.sh` passes; clippy with the workspace lints is clean for `oss-node --all-features`.

## Test plan

- AC-1: `every_recorded_row_decodes_and_re_encodes` in `crates/stock-wire/tests/shard_lifecycle/main.rs`; field checks in `a_java_failure_reads_with_its_message_and_cause`, `gateway_requests_read_their_shards`, `a_batch_answer_carries_a_null_per_shard`, `store_answers_a_rust_node_writes_are_what_java_writes`.
- AC-2: `the_reports_a_rust_node_sends_are_what_java_writes`, `started_shard_answers_a_rust_node_writes_are_what_java_writes`, `a_batch_answer_carries_a_null_per_shard`, `store_answers_a_rust_node_writes_are_what_java_writes`.
- AC-3: `recorded_shard_started_reports_decode_and_are_answered_empty`, `recorded_store_listings_decode_and_answer_what_was_asked`, in `tests/shard_lifecycle/live.rs`.
- AC-4: `every_prefix_is_refused_and_no_byte_change_panics`; `a_declared_count_never_reserves_past_what_decodes` in `tests/shard_lifecycle_alloc.rs`, its own binary for the process-wide counting allocator; unit tests in `src/gateway/mod.rs` and `src/cluster_shard/mod.rs`.
- AC-5: the tree checks and clippy.
- AC-6: `an_assigned_primary_is_opened_and_reported_started_with_each_new_state` in `crates/node/src/stock/data_plane/tests.rs`.
- AC-7: `a_refused_open_is_failed_with_term_zero_and_resent_until_the_table_drops_it`, `no_bucket_fails_every_copy_by_name`.
- AC-8: `an_unsent_report_is_owed_until_sent`, `with_no_manager_nothing_is_reported_until_one_is_elected`, `a_replica_is_promoted_a_demoted_primary_failed_and_a_moved_copy_closed`, `an_active_copy_not_held_is_failed_without_opening_it`, `a_relocation_onto_the_member_is_failed_by_name`.
- AC-9: `peer_recovery_is_refused_by_name`, `the_thread_acts_only_on_its_leaders_states_retries_and_closes_at_stop`; `a_newer_state_wakes_a_waiter`, `following_and_closing_are_changes`, `an_empty_slot_waits_to_its_deadline` in `crates/node/src/stock/committed_tests.rs`.
- AC-10: the tree checks and clippy.
- AC-11: `a_marked_index_is_served_as_its_descriptor`, `split_settings_are_left_out_and_ebs_is_its_own_format` in `crates/node/src/stock/data_plane/projection_tests.rs`.
- AC-12: `a_generation_moves_only_with_the_descriptor_and_is_never_reused`, `every_write_is_refused_as_denied`, `an_index_whose_record_failed_is_left_out_by_name`, `a_listing_pages_through_the_projected_names`.
- AC-14: `a_member_serving_a_mode_reads_its_object_store_under_its_own_id`, `what_a_member_does_not_run_is_refused_by_name` in `crates/node/src/stock/config_tests.rs`; `a_bucket_enrols_the_members_lease_and_writes_nothing_else`, `an_earlier_processs_epochs_are_kept_and_the_next_one_taken`, `the_lease_renews_when_due_and_lets_go_through_its_releaser` in `crates/node/src/stock/data_plane/bucket_tests.rs`.
- AC-15: `only_a_listed_member_following_the_states_manager_holds`, `the_lease_is_renewed_only_while_held_and_let_go_once_when_not`, `a_revoked_lease_lets_go_of_the_shards` in `crates/node/src/stock/data_plane/fence_tests.rs`; `a_member_serving_a_mode_enrols_its_lease_under_its_name` in `crates/node/src/stock/tests.rs`.
- AC-16: `a_closed_shard_gives_its_head_back_and_another_node_takes_every_write` in `crates/node/tests/writer_close_shard.rs`; the handlers' existing tests in `crates/node/tests/roles/bulk_handler.rs` and `crates/node/tests/server/read_forward.rs`.
- AC-13: `a_routed_index_carries_the_routing_shards_stock_routes_by`, `a_closed_index_is_served_closed_and_reopened_open`, `every_descriptor_change_is_recorded_in_its_change_stripe`, `a_stripe_keeps_only_the_last_changes`, `a_later_projection_never_reuses_an_earlier_ones_generation`.
