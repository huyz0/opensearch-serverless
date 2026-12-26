# Stock index close on Rust members

## Serves

Milestone M3 of [ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md): closing and opening a `hybrid` index whose copies Rust members hold, which slice 2b of the [stock switch](../stock-switch/SPEC.md) needs (a delta restore goes into a closed target), and which users and ISM ask on their own.

## Decision

Options brief `/mnt/project-files/stock-mode/m3-slice2b-options.md` (project files), section "Decision". Two independent reviews agreed that close support ships first, on its own. They also agreed it must:

- check the close's own block (id and uuid) in the applied state;
- hold writes back while it verifies;
- fail when anything acknowledged is left unpublished;
- open closed replicas as well as closed primaries;
- answer one copy at the `[s]` hop on purpose.

## Change

Before this change, a close of a `hybrid` index failed: the member had no handler for `indices:admin/close[s]` (`acknowledged: false`, and the index stayed open).

- **`indices:admin/close[s]`** (`shard_actions/close.rs`) reads `TransportVerifyShardBeforeCloseAction.ShardRequest`: the replication fields, the closing `ClusterBlock`, then `phase1`. It reads the request whole, and only a primary held here may answer it (`ShardNotFoundException` / `RetryOnPrimaryException` otherwise). It asks `Shards::verify_close` and answers `ShardInfo` 1/1. A hybrid replica reads the bucket, so there is no `[s][r]`. The default `verify_close` refuses by name.
- **The engine** (`data_plane/closed.rs`, `Closing`, wrapping the writers under the restore engine) handles each phase:
  - Both phases first need the close's block (id 4 and the request's uuid) on the index in the member's applied state. Otherwise the answer is Java's "must be blocked by [4] before closing".
  - Phase 1 does nothing: a serverless write is durable before it is acknowledged.
  - Phase 2 first waits, for at most 30 s, until no write of the index is in flight in the engine. A write is counted before it looks for the block and released once the writer answers. A write counted after the block was applied finds the block and is refused. So once nothing is in flight, no write can be acknowledged after the verify, which is what Java gets by taking every operation permit. Then it runs `WriterRole::verify_published` (`writer/close.rs`): that publishes the shard in full, as a copy's close does, and then, with the shard's groups held back (`quiet_slot`), checks that nothing acknowledged is left unpublished. The shard stays held. The close fails, as it does on a Java primary that cannot verify, when writes are still in flight at the bound, when a write races the check, when the shard is pinned, splitting, failing or released, or when the shard is not held here.
  - While the applied state holds the block, a `bulk` reaching the engine is refused with `NodeClosedException`, naming the block. On a remote primary hop, that exception is the one failure (apart from a lost connection) that a Java coordinator retries. After the next state it checks the index's blocks itself, so its client gets Java's own `cluster_block_exception` or `index_closed_exception`. The `illegal_state_exception` (500) that the rig first showed is gone. Writing a `ClusterBlockException` would need the transport's exception writer to carry the blocks.
- **The ledger** (`data_plane/plan.rs`): `Assigned` carries whether the state holds its index closed. A copy held under the other open-or-closed state is closed and opened again, even under the same allocation id, as Java removes an index whose state changed (`removeIndicesAndShards`). Java's primary allocator reuses the in-sync allocation id across a close and an open, and the rig's member log shows the same id before and after. Without this, the writer would keep its head through the close, and a primary opened while closed would never take its head on reopen.
- **Closed copies:** a copy of an index the applied state holds `CLOSE` (same uuid) is prepared ready and opens nothing, primary or replica, opened or promoted. Java reports it started on a `NoOpEngine`. The open copy's close has already given its writer's head back, so when the index opens again, the copy opens from the bucket like any other. Stats, searches and writes of a closed index are refused by Java before they reach a member.

Not changed: the serverless node; reads and writes of an open index; the restore engine (a restore into a closed index is slice 2b's).

## Acceptance criteria

- AC-1: Both phases of a `close[s]` read whole reach the engine with the close's block id, uuid and phase, and each is answered 1/1 with no failures. A copy that is not held or is not primary is refused before the engine, and the default `verify_close` refuses by name. Bytes past the end, or a request naming no shard, are refused unread.
- AC-2: On a member's real writers over an emulated bucket:
  - With no block applied, or another close's block, both phases are refused naming "must be blocked by [4]".
  - Under the block, phase 1 makes no PUT. Phase 2 publishes the acknowledged writes (PUTs), a repeat makes none, and the primary stays held.
  - A primary not held here cannot verify.
- AC-3: Once the close's block is applied, a bulk reaching the engine is refused naming the block, and accepted again once the block is gone.
- AC-4: A closed index's copy, primary or replica, opened or promoted, holds no head. Once the index is open again, the primary takes its head and reads the write taken before the close. The ledger closes a held copy and opens it again when its index closes, and again when it opens, under the same allocation id.
- AC-6: The verify pass publishes only once a write that passed the block check before the block was applied has been answered. A write arriving after the block is refused with `NodeClosedException`.
- AC-5 (rig): with two members holding `0-all` copies:
  - While a client writes the whole time, the close is acknowledged. Every write is acknowledged or refused by the close's block or the closed index, and none fails otherwise.
  - Closed, the index is green with every copy started, and a write is refused as `index_closed_exception`.
  - A member killed and started again while closed gets its closed copies back.
  - Opened, every acknowledged write is found, the count is the loaded documents plus the acknowledged writes, and new writes land on every shard.

## Test plan

| AC | Test | It fails when |
|---|---|---|
| AC-1 | `close_tests`: `both_phases_reach_the_engine_with_the_closes_block_and_answer_one_copy`, `a_close_reaching_no_primary_held_here_is_not_asked_of_the_engine`, `an_engine_refusing_the_close_fails_it_and_the_default_refuses_by_name`, `a_close_with_bytes_past_its_end_or_naming_no_shard_is_refused_unread` | the request is misread or a replica answers |
| AC-2 | `a_held_primary_verifies_only_under_the_closes_block_and_publishes_every_write`, `a_primary_not_held_here_cannot_verify` | the block check is dropped, or phase 2 does not publish |
| AC-3 | `a_write_is_refused_once_the_closes_block_is_applied` | a write after the block is accepted |
| AC-4 | `a_copy_of_a_closed_index_opens_nothing_and_opens_again_once_the_index_does`, `a_copy_held_open_is_closed_and_opened_again_when_its_index_closes_and_opens` | a closed copy takes a writer head, or a reused allocation id hides the change |
| AC-6 | `the_verify_pass_publishes_only_once_the_writes_in_flight_are_answered`, `a_write_is_refused_once_the_closes_block_is_applied` | a write in flight is acknowledged after the verify |
| AC-5 | `docs/specs/stock-index-close/rig_close.py` | anything above, against Java 3.10.0 |

## S3 request budget

- A close: phase 1 makes none. Phase 2 makes one publish (segment PUTs and a register write) only when the shard has unpublished writes, and none otherwise. No LIST.
- A closed copy makes none, so a closed index is idle.
- Opening again costs what any open of a held primary costs.

## Switch

None. This adds behaviour where a close used to fail outright, with no downside.

## Risks and not in this change

- The block check reads the member's applied state with no wait for the request's routed version. Java's manager sends `close[s]` only once every node has applied the state that holds the block, and the member sets its applied state before it acknowledges that state.
- The verify pass waits up to 30 s for writes to drain, on a close lane of its own (2 threads). The shared workers carry publications and follower checks, and a write in flight may wait on those, so they are never held by the wait.
- If this member still holds the block after the coordinator dropped it (a failed close whose block was removed before the member applied that state), the coordinator retries the refused write until the request times out, then fails it with `node_closed_exception`. This is rare and lasts only while the member lags.
- No `[s][r]` to replicas: a hybrid replica holds no writes of its own.
- A closed copy answers the gateway allocator as held (from the in-sync ids), with `primary` false because no writer holds it. Java allocates a closed index's primary from any in-sync copy.
