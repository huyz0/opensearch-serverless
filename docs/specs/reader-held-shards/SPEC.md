# Reader held shards: tell a shard's new writer which readers have it open

## Serves

Closes the gap [writer-push-sender](../writer-push-sender/SPEC.md) lists under Risks: the readers a writer pushes to beyond the ranked ones live only in its memory, so after a crash, a restart or a move the new writer pushes only to the ranked readers, and a reader that opened under an older ranking serves its old commit until it reopens the shard.

## Change

A new transport action, `internal:serverless/commit/held` (`crates/transport/src/actions/held.rs`), exists only between Rust nodes. Its request names the reader and up to 4,096 shards, each with its index uuid. Its answer carries, for each shard and in order, the commit the writer last published when it holds the shard and the answer has room (8 MiB in all).

On the writer, `HeldHandler` (`crates/node/src/held_handler.rs`) counts the reader as having each named shard open, as an answer to a push does, so the shard's next commits are pushed to it. It answers the newest commit from memory, so a reader that missed the takeover's first commit on a shard that has gone quiet still gets it. A shard the node does not hold yet is counted all the same: the reader names the node that write routing sends the shard to, which takes the shard with its next write.

On the reader, `HeldAnnouncer` (`crates/node/src/held_announce.rs`) keeps, for each shard open here, the writer it last told: the node that rendezvous placement routes the shard's writes to over the live writers (not revoked, with the ingest role, not departed), with that node's ephemeral id. Once a second, a pass compares the writers' leases with the ones it last saw. When they are unchanged, it looks up only the shards it has not told yet. Each writer that is new for some shards gets one request for all of them, and the reader takes the commits the answer carries. A shard this node writes itself is not sent. A send that fails is tried again at the next pass. A writer that refuses the action (a Java node) is counted as told.

## Acceptance criteria

- AC-1: the request and its answer round-trip on the wire, and more than 4,096 shards are refused on reading either.
- AC-2: the writer counts the reader as having each named shard open, answers the newest commit of each shard it holds, stops adding commits once the answer would pass 8 MiB, and does not count its own node's reader.
- AC-3: each open shard is told to its writer in one request a writer, and a pass with nothing new sends nothing.
- AC-4: after a writer crashes, only its shards are told, each to its new writer; a writer that restarts (a new ephemeral id) is told its shards again, and one that kept its lease is not.
- AC-5: a request that does not arrive is sent again at the next pass, including to a writer that is new for the shard; a refused one is not.
- AC-6: the commits an answer carries are taken; an answer whose entries do not line up with the request is dropped; a shard this node writes is not sent; a shard closed and opened again is told again; a revoked, departed or reading-only node is no writer; more shards than a request takes are split.
- AC-7: in a booted cluster of five nodes, after the shard's writer crashes, every live node that had the shard open counts the next write, ranked or not.

## Test plan

Wire tests in `crates/transport/tests/wire/held.rs`. Unit tests over fakes in `crates/node/src/held_handler/tests.rs` and `crates/node/src/held_announce/tests.rs`. One booted-cluster test, `crates/node/tests/held_readers_wired.rs`, seen failing with the announcer's pass removed.

## S3 request budget

None. The request goes between nodes; the answer comes from the writer's memory; the announcer reads only the leases the node already holds.

## Cost

- Transport: no message in steady state. One request per (reader, writer new for some of its open shards) when a writer crashes, restarts or joins, and one when a reader opens a shard whose writer it has not told. An answer is at most 8 MiB.
- CPU, idle pass: comparing the live writers' ids with the last pass, and copying the open set's keys (at most the open-index pool, a few thousand). This is tens of microseconds a second.
- CPU, a change of writers: one rendezvous owner lookup per open shard over the live writers, which is milliseconds for thousands of shards over hundreds of writers, once per change.

## Switch

None. It adds no object-store request and sends nothing in steady state. Without it, a reader the new writer does not rank serves a stale commit after every takeover until it reopens the shard. The push itself keeps its own switch (`enabled` on the sender), and the announce only makes a reader count as open, so with pushing off nothing more is pushed.

## Risks

- A planned move (placement prepare) seeds the new holder from the reader's next pass only once the leases show the move, not at the prepare. Carrying the open readers on the prepare is a later slice.
- The writer's map of open readers is bounded (4,096 shards, least recently pushed forgotten). A reader it forgets is not told again until the writer changes, so past the bound it falls back to reopening.
