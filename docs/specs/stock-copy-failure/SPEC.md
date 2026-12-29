# Stock shards on a Rust node: a copy that fails while open is reported

## Serves

[ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md), milestone M4 acceptance: a stock copy on a Rust member whose engine fails after it started is reported failed to the manager, as Java's `IndexShard.failShard` reports it (`ShardStateAction.localShardFailed`). Until now the member let the copy go and told no one: the manager kept routing to a copy that was gone, and a failed primary was never replaced.

## Change

- `crates/node/src/stock/stock_shards/lost.rs`: `StockShards::lose` shuts a copy whose engine failed, forgets that slot only (a copy opened since under the shard stays), and records it lost (shard, allocation id, reason), once a copy until taken.
- Every place a held copy's engine fails now loses it: a primary's write, get, refresh or search (`StockShards::run`), a primary's flush before it reaches its copies (`primary_broadcast.rs`), a step of a recovery it is the source of (`primary_source.rs`), a replica phase whose open engine failed under it, and a failed primary term transition (`replica_permit.rs`). Stats read the engine without `run`; a stats failure does not fail the copy.
- `crates/node/src/stock/data_plane/engine.rs`: `Engine::lost` (none by default; the split and the placement guard forward it). `crates/node/src/stock/data_plane/mod.rs`: at each wake the data plane takes the lost copies and records each one its ledger holds under that allocation id as failed (`shard failure, reason [<reason>]`, as Java's `FailedShardHandler` words it, the reason as its exception, marked stale); the plan then reports it with every state until the routing table drops the allocation id, as it already does for a copy that failed to open.

Not changed: a promotion or resync failure is reported as before (`failed updating shard routing entry`, `exception during primary-replica resync`); a replica's recovery failure is reported by the data plane's open step.

## Acceptance criteria

- AC-1: A lost copy is shut and forgotten, recorded once however often it is lost before it is taken, and taken once; losing a stale slot keeps the copy opened since.
- AC-2: A replica whose term transition fails, and a replica whose engine fails under a replica phase (a flush that cannot roll its translog), are let go and recorded lost.
- AC-3: A primary whose flush fails its engine is let go and recorded lost, and its copies are not asked to flush.
- AC-4: The data plane reports a lost copy it holds as `shard failure, reason [<reason>]`, marked stale, at its next wake with no new state, again with a newer state while the table keeps its allocation id, never after; a lost copy under another allocation id is not reported.
- AC-5: On the stock rig, a Rust primary with a Java replica whose translog directory is replaced by a file fails on a forced flush; the member reports it, the manager promotes the Java replica, and once the file is gone the member recovers a new replica counting every write (`rig_failure.py`).

## Test plan

AC-1: `lost_tests.rs`. AC-2: `replica_follow_tests.rs`, `replica_writes_tests.rs` (a refused document keeps the copy). AC-3: `primary_broadcast_tests.rs`. AC-4: `data_plane/failed_tests.rs`. AC-5: `rig_failure.py` against `rig.py up --nodes 2`; before this change the manager never promoted the Java replica.

## S3 request budget

Unchanged: stock copies are on local disk; a report is one transport request to the manager.

## Switch

Behind `serverless.node.stock_shards` (off by default), as every stock copy. No switch of its own.

## Risks

- A failure the engine does not mark as failed (a document refused) is not a lost copy: only `LocalShard::failure` decides.
- The report waits for the data plane's next wake (at most a second).
- A replica still recovering whose engine fails under a replica phase is not lost here: its recovery fails it, and the data plane's open step reports that.
- A recovery source step whose engine fails loses the primary; no unit test drives a failing engine through a source step, the path shares `lose` with the tested ones.
