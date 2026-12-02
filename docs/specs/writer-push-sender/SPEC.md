# Writer push sender: tell the shard's readers of a new commit

## Serves

Parity plan R6.5 (the reader takes pushes), fourth slice, and [ADR 0016](../../adr/0016-native-transport-and-early-revoke.md). Sends what [reader-push-wire](../reader-push-wire/SPEC.md) defines to the handler of [reader-push-handler](../reader-push-handler/SPEC.md).

## Change

`oss-node` gains `push_sender` (`crates/node/src/push_sender.rs`, `writer` feature): `PushSender::published` sends the commit register value a publish wrote to the readers placement ranks first for the shard, other than this node, and to the readers that answered a push that they have the shard open, at most 16 sends in flight, and keeps which of them answered that they have the shard open. Who the readers are (`PushTargets`) and how a push reaches one (`PushLink`) are traits, so the sender is tested without sockets; the transport-backed link and the placement-backed targets are the next slice.

A push is sent after the publish, off the write path. A reader that has a shard open learns of a commit only from a push, so a lost push leaves it on the commit it holds until the next publish, which for a quiet shard never comes. So a push a reader does not answer is kept for it (`crates/node/src/push_retry.rs`): the reader is *silent*, and until it answers, publishes keep the newest commit of each shard for it instead of sending, and it gets one probe at a time, after 100 ms, 400 ms, 1.6 s, 6.4 s, 25.6 s and then every 60 s. A reader that answers a probe is sent the rest of what it is owed, a wave at a time, at most 64 a round, until a send to it fails. A silent reader is given up only after four probes and once it no longer holds a lease (or announced a leave): its owed pushes are dropped and counted, and it is no longer counted as having any shard open. At most 4,096 pushes are owed; past it a failed push is dropped and counted. A resend is harmless: a reader keeps a pushed commit only when it is newer than the one it holds.

The map of readers with the shard open is bounded at 4,096 shards; past it the shard pushed to longest ago is forgotten, and counted.

The readers placement ranked when a reader opened a shard are not always the ones it ranks at the next publish (a node joins or leaves), and a reader that opened under the old ranking still serves from what it opened. Pushing to the readers that answered open keeps them current; each one that closes the shard answers not open and is dropped.

Not changed, by design and listed: the inline blocks a push may carry (empty here), the writer answering newest-commit, the reader asking it, the tail overlay.

## Acceptance criteria

- AC-1: a published commit is sent once to each target, with the index name, uuid, shard, the commit bytes as published, and the descriptor's mapping and settings versions.
- AC-2: a target that fails does not stop the others, and is counted as a failure; the others are counted as sent.
- AC-3: with no targets, or with pushing off, nothing is sent.
- AC-4: the readers that answered open are remembered per shard and forgotten when one answers not open.
- AC-5: the remembered shards stay within the bound, and past it only the shard pushed to longest ago is forgotten.
- AC-6: a reader that answered open keeps getting the shard's commits after placement stops ranking it, until it answers not open; a push only other builds hear of does not go to it.
- AC-7: a push a reader does not answer is sent again after each wait in turn, with no new publish, until the reader answers; a newer publish replaces the commit owed and does not restart the waits.
- AC-8: a silent reader, ranked or not, is sent nothing but its probes, so one that died costs one send and then one probe a wait, however often its shard publishes; once its lease is gone it is given up and no longer counted open.
- AC-9: a silent reader that still holds its lease is probed on at most every 60 s, and when it answers it gets the newest commit of each shard it was owed.
- AC-10: a reader that fails while catching up is owed the rest without being sent it; a round catches up at most 64 pushes and the next probe sends the rest; at most 16 sends are in flight at once; at most 4,096 pushes are owed.
- AC-11: the node's push worker sends a lost push again with no new commit.

## Test plan

Unit tests in `crates/node/src/push_sender/tests.rs` over recording fakes of both traits, with the time passed in; `crates/node/src/push_retry/tests.rs` for the owed set alone; `crates/node/src/commit_push/tests.rs` for the worker.

## S3 request budget

None: a push goes between nodes and touches no store.

## Switch

`enabled` on the sender, on by default as the shell's `serverless.search.commit_push.enabled`: the push costs no object-store request and moves a reader forward at once.

No new switch for the resends or the open readers. Neither adds an object-store request. When every reader answers and placement has not changed, the open readers are the ranked ones and nothing more is sent. A resend happens only after a push went unanswered, and a silent reader costs less than before, where every publish sent to it and waited out the 500 ms timeout: now one send, then one probe a wait. An open reader placement no longer ranks costs one transport call a publish of its shard until it closes the shard, and without it that reader serves an old commit.

## Risks

- A slow reader holds the sending call for the link's timeout; the caller sends after the publish, off the write path. A probe round is one wave of at most 16, so a round of dead readers holds the worker for one timeout.
- The open readers and the owed pushes live in the writer's memory: after a takeover or a restart, the new writer pushes only to the ranked readers, and a reader that opened under an older ranking hears of nothing until it reopens. Closing that needs readers to say what they hold, which this does not do.
