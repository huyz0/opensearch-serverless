# Stock write path: read sources before the copy is locked (M4 S7)

## Serves

Milestone M4 of [ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md), item 6: a Rust data node indexes at least as fast as a Java one ([stock-m4-bench](../stock-m4-bench/SPEC.md)). The bench holds at 3 shards, but one shard on a Rust node indexed at 70k docs/s against Java's 83k to 87k. A CPU profile of a one-shard load put every write on one thread: the node applies a whole shard bulk under the copy's lock, and a third of that time was reading each `_source` against the mapping's fast-ingest plan, work that needs no shard state. A second, smaller cost was copying the whole shard request into a replica phase even for a copy with no replicas.

## Change

- `oss-doc` `fast`: `FastIngest::plan` gives the current compiled plan as a `FastPlan` (compiling it when the mapping or the indexer's numbered fields changed, `None` when every source takes the complete path); `FastPlan::prepare` reads a source against it with no shard held, under the same source bound; `FastIngest::admits` says whether a `Fast` read that way is still what the fast path would read now: same plan (plans are interned by content in `lucene-engine`, so an unchanged mapping compiles to the same one), not marked stale, the same numbered fields, no nested mapping. `FastIngest::prepare` now goes through `plan`.
- `oss-shard-engine` `Shard`: `fast_plan`, `read_ahead` (an associated function: an unrouted source with an encodable id, read against a plan) and `index_read`, which is `index_routed` with a source read ahead; the shard uses it only when `admits` says so, else reads the source itself as before. `index_routed` calls `index_read` with nothing read ahead, so the hybrid writer's path is unchanged.
- `oss-stock-engine` `LocalShard`: `fast_plan` (`None` once the shard failed), `read_ahead` and `index_read`, as above; `index` calls `index_read` with nothing.
- Node `stock_shards` `bulk` (`read_ahead.rs`): when some operation is an unrouted source, takes the plan under the copy's lock (a bulk of only deletes or routed sources compiles nothing new), releases it, reads the request's unrouted sources against that plan up to 8 MiB of source bytes (`READ_AHEAD_BYTES`; a read document holds about twice its source at peak, so at most about 16 MiB a bulk outside the lock whatever its frame size), then locks the copy again and applies the operations with what was read. From the source that passes the bound on, sources are read in place. A bulk's own mapping growth, or another bulk's in between, makes `admits` refuse the read and the shard reads that source again.
- Node `primary_writes` `replicate`: builds the replica phase only when there is a replica to send it to.

Not changed: any setting, request, answer, translog or Lucene content, or the hybrid writer.

## Acceptance criteria

- AC-1: a source read ahead against a plan gives the same documents as the fast path reading it in place, and a plan declines a source over the fast path's bound (`crates/doc/tests/it/fast_ahead.rs`).
- AC-2: the fast path refuses a read once a field was numbered or the mapping was marked changed since its plan was given out, and admits it again for an identical recompiled plan (`crates/doc/tests/it/fast_ahead.rs`, seen to fail with the staleness checks removed from `admits`).
- AC-3: a shard indexes sources read ahead in batches across mapping growth with the same results, gets and live count as sources it reads itself; a source read against another shard's plan, with both plans current, is read again; a routed source is not read ahead (`crates/shard-engine/tests/it/shard_read_ahead.rs`, seen to fail with the `admits` guard removed); a stock shard logs and answers a source read ahead as one it reads itself, and a failed stock shard gives no plan (`crates/stock-engine/tests/engine_read_ahead.rs`, `engine_local.rs`).
- AC-4: one node bulk mixing a delete, a routed source, a create and a source that grows the mapping answers and stores as the same operations sent one bulk each; only unrouted sources want a plan, and the read stops for good at its byte bound (`crates/node/src/stock/stock_shards/tests.rs`); the node's stock tests pass (`cargo test -p oss-node --all-features --lib stock`).
- AC-5: on the rig, the data node bench at 1 shard indexes faster than before the change, and the default bench verdict still holds (`scripts/stock-rig/bench/datanode.py`, provisional).

## S3 request budget

None: stock copies are on local disk; no object-store call is added or removed.
