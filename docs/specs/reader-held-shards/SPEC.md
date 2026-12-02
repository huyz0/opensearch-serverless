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

A planned move hands a busy shard to its rendezvous owner over the writers placement sees, which readers told already, but the old holder also knows readers that told it before the writers changed, and its own reader, which no pass tells. So the old holder's placement prepare carries the readers: a trailing list on `internal:serverless/placement/prepare`, written only when it has entries (so a prepare with none is the bytes it was), at most 4,096 ids, refused on reading past that. The holder names its own node first (its reader is fed by its own writer, not by a push, and after the move needs the new holder's pushes), then the readers it pushes the shard to, without the node asked; a longer list is cut at the bound, not refused. The new holder, once it has prepared the shard, counts each named reader but its own node as having the shard open, as a held request does; a refused prepare counts none. A reader that does not have the shard open answers the first push not open and is dropped. A node that does not know the field reads the prepare as before and ignores the rest.

A shard can be held away from its rendezvous owner: it stays with its holder after a writer joins (hand-back is off by default, and moves only shards being written), or a nearly full node steered it to a member with room. Write routing still reaches the holder (the rendezvous owner forwards to it), but a reader that opens the shard tells the rendezvous owner, so the holder never pushes to it. So a held answer now says, for each shard named, where the shard is: held there, held by a node the writer knows from memory (it handed or steered the shard there lately, or a write it got was refused because the head names that holder), or not known. It reads no head, so it costs no object-store request. The list follows the commits, one entry a shard, and is written only when there are entries; a reader that does not know it ignores it, and an answer without it (a writer of an older build) changes nothing.

A reader told that another live writer holds a shard tells that node at its next pass, asking for commits, and from then on reminds it, also after the writers change, while that node holds a live writer lease. When that node answers that it knows nothing of the shard, or leaves the leases, the shard goes back to the node write routing names, told afresh. A hint naming the node that answers or no live writer is ignored, and at most three are followed for a shard between reminders, so two writers naming each other cost a few requests, not one a pass. The reader keeps at most 16,384 such hints.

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
- AC-13: a held answer says of each shard named whether the writer holds it, which node it knows holds it (one it handed or steered the shard to, or the holder a write found), or that it does not know, with no store request; it round-trips on the wire after the commits, an answer without it is the bytes it was and reads with none, and a misaligned list or an unknown place is refused. The reader tells the named holder at its next pass and reminds it there, also after a writer joins; it goes back to the routed writer when the holder answers not known or leaves, and is not sent the shard again by an old hint when it returns; it ignores a hint naming the answering node, itself or no writer, or one kept for an index since made again under its name; it follows at most three between reminders, counting those that led to a node that knew nothing, and is then quiet until the next reminder.
- AC-12: a placement prepare carries the holder's own node and the readers it pushes the shard to, without the node asked, cut at 4,096; it round-trips on the wire, a prepare without readers is the bytes it was and reads with none, and more than 4,096 are refused both ways; the new holder counts every named reader but itself once it prepared the shard, and none on a refusal.

## Test plan

Wire tests in `crates/transport/tests/wire/held.rs` and `crates/transport/tests/wire/placement.rs`. The prepare's readers in `crates/node/tests/roles/cluster_prepare.rs`, `crates/node/tests/writer_warm_move.rs`, `crates/node/tests/writer_prepare.rs` and `crates/node/src/commit_push/tests.rs`. Unit tests over fakes in `crates/node/src/held_handler/tests.rs`, `crates/node/src/held_announce/tests.rs` (with `tests/moved.rs` and `tests/writers.rs` beside it) and `crates/node/src/push_open/tests.rs`; the push sender's threads in `crates/node/src/push_sender/tests.rs`; the reader's answer in `crates/node/src/search_tests.rs`. One booted-cluster test, `crates/node/tests/held_readers_wired.rs`, seen failing with the announcer's pass removed.

## S3 request budget

None. The request goes between nodes; the answer comes from the writer's memory; the announcer reads only the leases the node already holds. The readers a prepare carries come from the old holder's memory and go to the new holder's.

## Cost

- Transport, steady state: one reminder a minute from each reader to each writer of its open shards, asking for no commits: a few hundred bytes plus about 40 a shard, and on the writer a lookup and an insert a shard.
- Transport, on a change: one request per (reader, writer new for some of its open shards) when a writer crashes, restarts or joins, and one when a reader opens a shard whose writer it has not told. An answer is at most 8 MiB.
- CPU, idle pass (once a second): sorting the fleet's leases, comparing the live writers' ids with the last pass, and reading the open set's generation. It does not read the open set.
- CPU, a change of open shards: copying the open set's keys (at most the open-index pool) and a lookup a shard.
- Transport, a shard held off its placement: one entry a shard on each held answer (a byte, plus the holder's id when one is named), and one more request per (reader, such shard) when a hint is followed.
- CPU, a held request: one lookup a shard in up to three maps of the writer's memory.
- Transport, a planned move: about 40 bytes a reader on the one prepare the move already sends; no new message.
- CPU, a planned move: one lookup on the old holder, one insert a reader on the new.
- CPU, a change of writers: one rendezvous owner lookup per open shard over the live writers, once per change. A reminder with the writers unchanged reuses the writer told and computes no owner.

## Switch

None of its own: it follows the commit push's switch and is off when the push is. It adds no object-store request, and in steady state sends only the reminders above. Without it, a reader the new writer does not rank serves a stale commit after every takeover until it reopens the shard.

## Risks

- A shard held away from its rendezvous owner reaches a reader that opens it only once the rendezvous owner knows its holder from memory: within 30 s of handing or steering it there, or once a write reached it and was refused for the holder. A rendezvous owner that has seen no write since it started knows nothing, and the reader then waits until the shard moves to it or a write teaches it. A redirect it keeps is cleared only by a failed forward, so a hint can name a node that has since let the shard go; that node answers not known and the reader goes back to the routed writer. A routed writer that keeps naming it costs at most three such round trips between reminders, and the reader keeps telling the routed writer, which pushes nothing for a shard it does not hold, until its redirect clears.
- Readers the old holder learns between its prepare and the head swap are not carried.
- The writer's map of open readers is bounded (4,096 shards, least recently noted forgotten). A shard it forgets is told again at the next reminder, up to a minute later.
- A reader that closes a shard, answers a push not open, and reopens the shard before the next reminder is pushed nothing until that reminder, up to a minute.
- The reader's id in a request is the reader's own claim, checked only as cluster-authenticated, as every forwarded request is.
