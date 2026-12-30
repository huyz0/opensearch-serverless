# Stock shards on a Rust node: a primary's replica phases tried again

## Serves

[ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md), milestone M4 acceptance: a Rust primary of a stock index treats a copy that is briefly overloaded or unreachable as Java's `ReplicationOperation` does. Until now any failed replica phase failed the copy at once, so a reset connection or a full write queue on a Java replica cost a whole peer recovery.

## Change

- `crates/node/src/stock/stock_shards/replica_retry.rs`: `StockShards::send` (moved from `primary_writes.rs`) tries a replica phase again, as Java's `RetryableAction` in `performOnReplica` does, when it fails with a `CircuitBreakingException`, an `OpenSearchRejectedExecutionException` or a `ConnectTransportException` (any of its subclasses), or the call could not connect, was reset or closed, met the wrong node or version at its handshake, or found no free socket (a garbled frame is not tried again). The delay is random up to a bound that starts at `indices.replication.initial_retry_backoff_bound` (50 ms, at least 10 ms) and doubles; tries stop at `indices.replication.retry_timeout` (60 s) or the caller's deadline, whichever is first. Both are read from the applied state's cluster settings, transient over persistent. Before each try, and again after its delay, a copy that left the primary's replication group in the newest applied state is answered `IndexShardClosedException` ("Replica left ReplicationGroup"), which no shard info counts; a primary no longer held fails the whole operation as `RetryOnPrimaryException`, and no copy is failed for it (`PendingReplicationActions`, `PrimaryShardClosedException`). A node the state does not list is not tried again (Java answers `NoNodeAvailableException`).
- Every replica phase goes through it: bulk, refresh, flush, global checkpoint sync and resync. `send_all` now names the shard.

## Acceptance criteria

- AC-1: Load and connect failures are tried again, a timeout and any other failure are not.
- AC-2: The retry settings are read from the cluster's settings, transient first; unset or unreadable ones default.
- AC-3: A delay is random between 1 ms and its bound.
- AC-4: A replica that refuses a bulk for load twice takes it on the third try; no copy is reported failed.
- AC-5: A replica that keeps refusing past the retry timeout is reported failed.
- AC-6: A copy that leaves the group while its phase is tried again is cut short and not counted a failure; a primary that closes meanwhile, or after its primary phase and before its replica phase began, fails the operation as `RetryOnPrimaryException` and fails no copy.
- AC-8: The delay bound doubles up to its cap.
- AC-7: On the stock rig, with every connection from the member to the Java replica's transport port reset for 4 s under writes, the replica stays in sync under the same allocation id and both copies count every write (`rig_retry.py`). The build before this change fails it: the replica is failed and left unassigned.

## Test plan

AC-1 to AC-6 and AC-8: `crates/node/src/stock/stock_shards/replica_retry_tests.rs`. AC-7: `rig_retry.py` against `rig.py up --nodes 2`, as root (iptables, setpriv).

## S3 request budget

Unchanged: replica phases are transport requests between nodes.

## Switch

Behind `serverless.node.stock_shards` (off by default), as every stock copy. No switch of its own: Java always retries.

## Risks

- A retrying phase holds its sending thread (and the bulk's primary permit, as in Java) up to the retry timeout; a relocation hand-off waits for it. Java schedules its tries without a thread, so here a copy that cannot be reached holds threads of the write lane (128), the refresh and flush lane (8, each phase at most 30 s) and the one global checkpoint sync thread (30 s a shard) until the manager drops its node, after which no try is made.
- A cancel is seen before a try and after its delay, not during it: the delay bound grows to 30 s at most.
- A retry after a reset may deliver a phase the copy already applied; replica phases are idempotent by sequence number, as in Java.
- `CallError::Busy` (no free socket, or no local transport memory) has no Java twin; it is treated as a connect failure.
