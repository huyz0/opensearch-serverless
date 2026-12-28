# Stock shards on a Rust node: a replica recovers from its primary

## Serves

[ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md), milestone M4 (a Rust data node holds stock index shards), slice S5b of the M4 plan, its first part: a Rust member holding stock shards (`serverless.node.stock_shards`, [stock-shards-on-rust](../stock-shards-on-rust/SPEC.md)) takes a replica copy of a stock index by peer recovery from its primary, on a Java node, and answers the checkpoint and lease syncs the primary then sends it.

## Change

- `crates/node/src/stock/stock_shards/recovery.rs`: an initializing replica copy recovering from its peer is prepared, before it opens, by a recovery on a thread of its own, as `PeerRecoveryTargetService` runs one: the copy's translog is replayed up to the global checkpoint it persisted, and the node holding the active primary is asked to start (`internal:index/shard/recovery/start_recovery`), naming the copy's last commit's files and the sequence number it needs operations from. The data plane's `prepare` answers pending while it runs, and the copy opens, and is reported started, once the primary answers. A primary that is not ready (a shard-state, shard-not-found, index-not-found or delay failure, a wrapped recovery engine failure of those) is asked again after 500 ms, a lost connection or a circuit breaker after 5 s, each time as a new recovery over the same directory, for at most 30 minutes (the defaults of `indices.recovery.retry_delay_state_sync`, `retry_delay_network` and `recovery_activity_timeout`); a cancel or any other failure fails the copy, naming the primary's reason. A copy the applied state no longer assigns here stops its recovery and is let go.
- `crates/node/src/stock/stock_shards/target_actions.rs`: the target actions (`filesInfo`, `file_chunk`, `clean_files`, `prepare_translog`, `translog_ops`, `finalize`) are applied to the copy's recovery under way through `oss-stock-engine`'s `RecoveryTarget`, under the copy's lock. A request naming another recovery is a shard not held; a request sent again with a request number already applied is answered without being applied again. A relocating primary's context (`handoff_primary_context`) is refused by name.
- `crates/node/src/stock/stock_shards/replica_syncs.rs`: the replica phases of `global_checkpoint_sync`, `retention_lease_sync` and `retention_lease_background_sync` on a stock replica held here (open, or recovering with its engine open). Another allocation id is a shard not held; an older primary term is refused as too old; a newer one is refused, since this member does not follow a promoted primary yet. The request's global checkpoint is taken, a checkpoint sync syncs the translog, and each answers the copy's local and synced global checkpoints.
- `slot.rs`: a copy's directory holds either the open engine or the recovery filling it; `RecoveryTarget::engine` gives the engine a recovery opened. The placement guard readies every copy on a member holding stock shards, so the replica's `prepare` is asked.
- The handlers are added only on a member holding stock shards.

Not in this slice: the primary's writes on a replica (`indices:data/write/bulk[s][r]`, still refused, so a write to an index with a replica here fails the copy, which the manager then places again), the resync after a promotion, promotion itself, a newer primary term, retention leases kept on the replica, re-establishing a recovery cut by the network (a new recovery starts instead), the recovery settings read from the cluster settings (their defaults are used), recovery rate limits on the target, a replica of a closed index, a relocating primary (S5d), a primary on this member recovering a Java replica (S5c), and search (S6).

## Acceptance criteria

- AC-1: An initializing replica asks the active primary's node to start a recovery naming the copy's allocation id, this node, and for a new copy no files and an unassigned starting sequence number; the files, chunks, clean step, engine open, operations and finalize the primary sends land, and the copy opens holding every document of the primary, its commit's and its translog's.
- AC-2: A copy whose directory holds a commit asks from its safe commit's next sequence number, sends its commit's files, and, when the primary holds the history, gets operations only, and holds every document.
- AC-3: A start answered with a delay or a shard-not-found failure is asked again, each time as a new recovery id, and the copy then opens; any other failure fails the copy with the primary's reason and the copy is no longer held; a copy assigned elsewhere while its recovery waits is let go and not asked for again. Failures are told apart as `RecoveryResponseHandler.onException` tells them.
- AC-4: Each target request sent twice under one request number is applied once and the recovery still completes; a target request naming no recovery under way is refused as a shard not held; a relocating primary's context is refused by name.
- AC-5: A checkpoint or background lease sync's replica phase on the copy held answers its local and global checkpoints at the request's global checkpoint; another allocation id is a shard not held, an older term is too old, a newer term is refused by name.
- AC-6: A member holding no stock shards adds none of these handlers.

## Test plan

- AC-1 to AC-6: `crates/node/src/stock/stock_shards/recovery_tests.rs`, with a primary in memory whose `oss-stock-engine` recovery source sends each request, encoded as on the wire, to the member's handlers.
- The rig run of a Java primary and a Rust replica comes with the replica's writes (part two), when an index with a replica here can take writes.
