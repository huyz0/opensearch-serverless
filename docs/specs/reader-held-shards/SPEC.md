# Reader held shards: tell a shard's new writer which readers have it open

## Serves

Closes the gap [writer-push-sender](../writer-push-sender/SPEC.md) lists under Risks: the readers a writer pushes to beyond the ranked ones live only in its memory, so after a crash, a restart or a move the new writer pushes only to the ranked readers, and a reader that opened under an older ranking serves its old commit until it reopens the shard.

## Change

A new transport action, `internal:serverless/commit/held` (`crates/transport/src/actions/held.rs`), exists only between Rust nodes. Its request names the reader, up to 4,096 shards, each with its index uuid, and whether it wants commits. Its answer carries, for each shard and in order, the commit the writer last published when it holds the shard, commits were asked for, and the answer has room (8 MiB in all).

On the writer, `HeldHandler` (`crates/node/src/held_handler.rs`) counts the reader as having each named shard open, as an answer to a push does, so the shard's next commits are pushed to it. It answers the newest commit from memory, so a reader that missed the takeover's first commit on a shard that has gone quiet still gets it. A shard the node does not hold yet is counted all the same: the reader names the node that write routing sends the shard to, which takes the shard with its next write. The writer's map of open readers (`crates/node/src/push_open.rs`) is now changed under one lock, so a push answer and a held request on the same shard cannot lose each other's reader, and finding the shard to forget at the bound is a lookup, not a scan.

On the reader, `HeldAnnouncer` (`crates/node/src/held_announce.rs`) keeps, for each shard open here, the writer it last told: the node that rendezvous placement routes the shard's writes to over the live writers (not revoked, with the ingest role, not departed), with that node's ephemeral id and the index's uuid. Once a second, a pass compares the writers' leases (sorted) and the open set's generation with the ones it last saw, and when both are unchanged and nothing is left to tell, it does nothing more. Otherwise each writer that is new for some shards gets one request for all of them, asking for commits, and the reader takes the commits the answer carries. Requests go out at most 16 at once. A writer a send fails to waits 1 s, then twice as long after each failure, up to 60 s, and until the first such wait ends a pass with nothing else changed does nothing; a writer that leaves the leases is forgotten. A writer that has no handler for the action (a Java node) is counted as told. A shard this node writes itself is not sent.

A writer can forget a reader it was told of: past its bound, or when the reader's lease lapsed for a moment and the writer gave it up. So every 60 s the reader reminds each writer of the shards it was told, asking for no commits, and forgets what it told of shards no longer open. A reminder adds the reader to a shard the writer keeps without counting the shard as used, so reminders of cold shards do not push the shards being pushed out of the writer's bound.

A reader that has a pushed commit waiting for its next search (the push took the shard out of the open set) now answers a further push as open: until that search, the shard is still open there, and the writer used to drop it.

With the commit push off, the reader does not announce.

A planned move hands a busy shard to a node that is not its rendezvous owner, and the leases never show it, so no reader's pass tells that node. Instead the old holder's placement prepare carries the readers: a trailing list on `internal:serverless/placement/prepare`, written only when it has entries (so a prepare with none is the bytes it was), at most 4,096 ids, refused on reading past that. The holder names its own node first (its reader is fed by its own writer, not by a push, and after the move needs the new holder's pushes), then the readers it pushes the shard to, without the node asked; a longer list is cut at the bound, not refused. The new holder, once it has prepared the shard, counts each named reader but its own node as having the shard open, as a held request does; a refused prepare counts none. A reader that does not have the shard open answers the first push not open and is dropped. A node that does not know the field reads the prepare as before and ignores the rest.

## Acceptance criteria

- AC-1: the request and its answer round-trip on the wire, and more than 4,096 shards are refused on reading either.
- AC-2: the writer counts the reader as having each named shard open, answers the newest commit of each shard it holds, stops adding commits once the answer would pass 8 MiB, answers none when none are asked for, and does not count its own node's reader.
- AC-3: each open shard is told to its writer in one request a writer, asking for commits; a pass with nothing new sends nothing and does not read the open set, whatever order the leases come in.
- AC-4: after a writer crashes, only its shards are told, each to its new writer; a writer that restarts (a new ephemeral id) is told its shards again, and one that kept its lease is not; an index made again under its name is told again.
- AC-5: a writer a send fails to is sent again after 1 s, 2 s, 4 s and so on, including one new for the shard, without holding back the other writers; requests to several writers are in flight at once; one with no handler for the action is not asked again; while a writer waits, a pass with nothing else changed does not read the open set.
- AC-6: the commits an answer carries are taken; an answer whose entries do not line up with the request is dropped; a shard this node writes is not sent; a revoked, departed or reading-only node is no writer; more shards than a request takes are split.
- AC-7: in a booted cluster of five nodes, after the shard's writer crashes, every live node that had the shard open counts the next write, ranked or not.
- AC-8: every 60 s each writer is reminded of the shards it was told, without commits; a shard closed and reopened between reminders is not told again, and one closed across a reminder is told afresh.
- AC-9: readers noted on many threads at once on one shard are all kept; past the bound the shard noted longest ago is forgotten; a reader given up leaves every shard; a reminder adds its reader without moving the shard's place.
- AC-10: a reader with a pushed commit waiting for its next search answers a push as open.
- AC-11: with the commit push off, a node that has a shard open does not move to a commit published after it opened.
- AC-12: a placement prepare carries the holder's own node and the readers it pushes the shard to, without the node asked, cut at 4,096; it round-trips on the wire, a prepare without readers is the bytes it was and reads with none, and more than 4,096 are refused both ways; the new holder counts every named reader but itself once it prepared the shard, and none on a refusal.

## Test plan

Wire tests in `crates/transport/tests/wire/held.rs` and `crates/transport/tests/wire/placement.rs`. The prepare's readers in `crates/node/tests/roles/cluster_prepare.rs`, `crates/node/tests/writer_warm_move.rs`, `crates/node/tests/writer_prepare.rs` and `crates/node/src/commit_push/tests.rs`. Unit tests over fakes in `crates/node/src/held_handler/tests.rs`, `crates/node/src/held_announce/tests.rs` and `crates/node/src/push_open/tests.rs`; the push sender's threads in `crates/node/src/push_sender/tests.rs`; the reader's answer in `crates/node/src/search_tests.rs`. One booted-cluster test, `crates/node/tests/held_readers_wired.rs`, seen failing with the announcer's pass removed.

## S3 request budget

None. The request goes between nodes; the answer comes from the writer's memory; the announcer reads only the leases the node already holds. The readers a prepare carries come from the old holder's memory and go to the new holder's.

## Cost

- Transport, steady state: one reminder a minute from each reader to each writer of its open shards, asking for no commits: a few hundred bytes plus about 40 a shard, and on the writer a lookup and an insert a shard.
- Transport, on a change: one request per (reader, writer new for some of its open shards) when a writer crashes, restarts or joins, and one when a reader opens a shard whose writer it has not told. An answer is at most 8 MiB.
- CPU, idle pass (once a second): sorting the fleet's leases, comparing the live writers' ids with the last pass, and reading the open set's generation. It does not read the open set.
- CPU, a change of open shards: copying the open set's keys (at most the open-index pool) and a lookup a shard.
- Transport, a planned move: about 40 bytes a reader on the one prepare the move already sends; no new message.
- CPU, a planned move: one lookup on the old holder, one insert a reader on the new.
- CPU, a change of writers: one rendezvous owner lookup per open shard over the live writers, once per change. A reminder with the writers unchanged reuses the writer told and computes no owner.

## Switch

None of its own: it follows the commit push's switch and is off when the push is. It adds no object-store request, and in steady state sends only the reminders above. Without it, a reader the new writer does not rank serves a stale commit after every takeover until it reopens the shard.

## Risks

- A reader that opens a shard after a planned move tells the shard's rendezvous owner, not the node it was handed to, so the new holder does not push to it until the shard moves again or the reader reopens it under a holder that ranks it. Readers the old holder learns between its prepare and the head swap are not carried either.
- The writer's map of open readers is bounded (4,096 shards, least recently noted forgotten). A shard it forgets is told again at the next reminder, up to a minute later.
- A reader that closes a shard, answers a push not open, and reopens the shard before the next reminder is pushed nothing until that reminder, up to a minute.
- The reader's id in a request is the reader's own claim, checked only as cluster-authenticated, as every forwarded request is.
