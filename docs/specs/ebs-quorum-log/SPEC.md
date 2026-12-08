# Quorum write log: the replica side

Status: slice 1 of [ADR 0901](../../adr/0901-quorum-write-log-for-ebs-indices.md), decided 2026-12-08 after two design reviews (both "accept with changes", agreeing on every blocking change; see Review). Built in two parts: 1a the replica state machine and its journal (crate `oss-quorum-log`, no wire), 1b the transport actions on a lane, the per-shard read and the boot wiring.

## Problem

ADR 0901 decides a BookKeeper-style quorum log for `ebs` indices: each node's log is held by the writer and two peers in other AZs. Every safety argument in the ADR (seal intersects every write quorum, a zombie is refused, a wiped disk never counts, recovery terminates) rests on what one replica promises. This slice builds the replica: what it accepts, what it refuses, and what it keeps across a crash. Nothing calls it until slice 2; `ebs` still answers 501.

## Placement

A new layer-2 crate, `oss-quorum-log` (std, `crc32fast`, `getrandom`; std's `File::try_lock` for the single-opener lock; in 1b `oss-format` for the frame header). Not `oss-node`: slice 2's writer calls the replica in process for its own copy, and `oss-writer` cannot depend on `oss-node`. Not `oss-writer`: ADR 0901 picks peers among live nodes in other AZs, which includes nodes built without the `writer` feature. `oss-writer` (slice 2) and `oss-node` (1b) depend on it.

## Shape

- `QuorumReplica` (`replica.rs`, group commit in `replica/group.rs`) over the pure state machine (`decide.rs`, `state.rs`): over every writer this node holds logs for. It decides each request under one lock and returns the records to write and the journal position the answer must wait for; it does no I/O. Per writer: the highest epoch seen and the seal floor, never forgotten (until slice 4's register GC). Per (writer, epoch): `start` (the lowest ordinal this replica holds contiguously, set by the epoch's first append), `last` (the last contiguous ordinal accepted), `lac` and `trim` (highest seen), and an index from ordinal to (segment, offset, length, CRC-32), never the bytes: 32 bytes an entry, asserted.
- `Journal` (`journal.rs`, opening in `replay.rs`, compaction in `compact.rs`): segment files `<dir>/journal/<seq:020>.seg`, each at most `SEGMENT_BYTES` (64 MiB). A segment begins with a header frame (magic, incarnation id, sequence) and a snapshot frame (every writer's floor and highest epoch, every live epoch's state). Records: `Epoch` (writer, highest, floor), `Entry` (writer, epoch, ordinal, `start`, `lac`, `trim`, frame bytes), `Raise` (writer, epoch, `lac`, `trim`, for a retry or an append below trim that raises them), `Recovered` (writer, epoch, ordinal, frame bytes). Frames are length-prefixed and CRC-32'd (the pin log's frame codec, copied with its own `MAX_RECORD` bound).
  - Replay reads segments in order (sequence numbers may skip: dead segments are deleted). A frame that is short or does not check is cut only at the tail of the newest segment. A bad frame whose declared length runs past the end, or is implausible, is a torn write and nothing after it is read; otherwise the walk goes on by declared lengths (never byte by byte, so entry bytes cannot pass for frames), and a good frame after the bad one refuses to open, as does a missing or mismatched header or entries that leave a hole in a run.
  - A failed write or fsync cuts the segment back to its length before the group (best effort, so a reopen without a reboot reads nothing unsynced) and breaks the journal.
  - A segment is deleted once it holds no live entry and a newer segment holds the snapshot. Compaction copies the live records of at most one mostly-dead segment (under a quarter live) forward a pass, after a group with nothing staged and at every roll (so it also runs under steady load), so no request waits on more than one segment's copy.
- `Incarnation`: 16 random bytes in `<dir>/incarnation`, made with an empty directory (file and directory fsynced), and repeated in every segment header. Open refuses when the file and the headers disagree, when the file exists with no segment, or when segments exist with no file. A short id file (its name durable, its bytes not) beside a single segment holding nothing is an unfinished start and starts again with a new id.
- `Disk` seam: the files a journal uses (create, append, read at, sync, truncate, delete, sync directory, list its own directory, exclusive lock). `FsDisk` over std; `MemDisk` for tests models synced and unsynced bytes, drops unsynced bytes at a modelled crash, and injects failures at any call.
- Open takes an exclusive OS lock on `<dir>/lock` and refuses if another process holds it (a single-opener guard on one volume, not a correctness lock between nodes). Before serving it fsyncs every segment and the directory, so page-cache bytes a dead process left unsynced are either made durable or the open fails.
- Group commit: callers decide under the lock and stage records into a buffer bounded by `MAX_STAGED` (64 MiB, reserved before copying; a caller waits for room). With one group in flight, up to twice that is held. One leader writes and fsyncs everything staged and advances the synced position. **Every answer waits until the synced position covers the highest journal position of any state it read**, including answers that write nothing (an identical retry, a repeat seal, an identical recover, a refusal). A failed fsync breaks the journal: every waiting and later request gets `Broken` until reopen.

## Requests

Every request names `writer` and `epoch`. Append and recover carry the replica's expected incarnation id (from the register's fragment); a mismatch is `WrongIncarnation` and changes nothing.

- `incarnation()`: the id, so a writer can record it before adding the replica to a fragment.
- `append(writer, epoch, incarnation, start, ordinal, lac, trim, bytes)`:
  - `Fenced { floor, highest }`: `epoch` below the writer's highest, or at or below its floor;
  - `TooLarge`: `bytes` past `MAX_FRAME` (16 MiB), permanent; `Full`: past a per-node bound, transient;
  - `Invalid`: `lac` not below `ordinal`, or `trim` past `lac + 1`;
  - epoch with nothing held: accepted only if `ordinal == start` (sets `start`), else `Gap { last: None }`. The writer names `start` = its fragment's first ordinal for a replica from the start, or its trim point for a replacement seeded with the tail (ADR 0901 Q7);
  - epoch held: `ordinal` below `trim` is success with no entry (raises `lac`/`trim` if valid); at or past `trim` but below `start` is `BelowStart` (this replica does not hold it); `ordinal <= last` is success if the stored bytes are identical (read back and compared byte for byte before anything is staged), else `Mismatch`; `ordinal == last + 1` is accepted; past that is `Gap { last }`. The fragment a request belongs to is not checked: across an ensemble change a surviving replica just continues its run.
  - An append at an epoch above the highest raises it in the same record group.
- Epoch and ordinal `u64::MAX` are `Invalid` (the codec stores optional numbers plus one).
- `seal(writer, epoch)`: the floor becomes at least `epoch`; answers `last` = max(contiguous last, trim − 1) or `None`, highest `lac`, and the incarnation id. Refused for a writer bound only past `MAX_WRITERS + SEAL_ROOM` writers; seal-only writers do not count against the `MAX_WRITERS` appenders. A repeat answers the same unless a recover landed in between.
- `recover(writer, epoch, incarnation, start, ordinal, bytes)`: only at or below the floor, else `NotSealed`; below `trim` is `Trimmed`, below `start` is `BelowStart`; an epoch held nothing of starts at `start`; must be contiguous: `ordinal <= last` needs identical bytes (`Mismatch` otherwise), `ordinal == last + 1` is accepted, past that is `Gap { last }`. So a successor crashing mid-recovery leaves a prefix, and the next seal answers a true last.
- `read(writer, epoch, from, to, max_bytes)` (the wire's): only at or below the floor, else `NotSealed`; entries in `[from, to]` in order up to `max_bytes`, capped at `MAX_READ_BYTES` (32 MiB; at least one entry), each checked against its CRC-32 on read (`Corrupt`); stops at the first ordinal it lacks and names it; `Trimmed { trim }` for `from` below trim. The replica never learns `closed(L)`: the caller passes `to = L`.
- `read_live` (crate API, not on the wire): the same read on the live epoch, for the writer's own copy in slice 2 (Gap resends, the tail copy to a replacement).

Bounds: `MAX_FRAME` 16 MiB; `MAX_ENTRIES` 1,048,576 a node (32 MiB of index); `MAX_WRITERS` 1,024 (plus room for seals); `MAX_EPOCHS` 64 live epochs a writer; `MAX_JOURNAL_BYTES` 64 GiB a node until 1b counts it in the local copy disk budget. Slice 2 obligation: the quorum committer closes a window below `MAX_FRAME` minus the record header, including the node-log header's running index.

Slice 3 obligation (verification review): say what a successor does with `BelowStart` from a replica whose run starts past the successor's first ordinal to recover (those ordinals are at or below some successor's LAC, so acked on a write quorum; the successor skips to the replica's start and does not count it for them).

Not in this slice: the wire and lane, per-shard reads (decoding the stored frame's node-log header at read time, keeping nothing in memory), counting the journal in disk use (all 1b); GC of sealed epochs and of writers by the register (slice 4); the writer's own copy calling `Replica` (slice 2).

## Failure model

- A dropped unsynced write is survived: nothing answered depended on it.
- A disk that loses synced bytes (an fsync that lied, a truncated or restored volume) without changing the incarnation is the one failure the quorum tolerates, counted as losing this replica. Nothing local detects it; it is outside the replica's promises. A wiped or rebuilt directory gets a new incarnation and is never counted for an old fragment.
- After a failed fsync the process answers nothing until reopen; reopen fsyncs before serving.
- Pages of an unsynced group that persist out of order (a later frame durable, an earlier one not) can leave a good frame after a bad one: open refuses, and the replica is rebuilt under a new incarnation (one replica lost, which the quorum tolerates).

## Acceptance criteria

- AC-1: Appends in order are held and read back byte for byte; an identical retry of a held ordinal is success with no record; other bytes at a held ordinal are `Mismatch`; past the next ordinal is `Gap` naming the last; an empty epoch accepts only `ordinal == start`; a replica continues its run across two fragments of one epoch, and a replacement seeded at the trim point accepts the tail.
- AC-2: An append below the highest epoch, at or below the floor, with a wrong incarnation, or with `lac`/`trim` invalid is refused and changes nothing; a higher epoch raises the highest; `seal` raises the floor, never lowers it, answers last, `lac` and incarnation, answers `trim − 1` for a fully trimmed epoch, and is accepted for a new writer past `MAX_WRITERS`.
- AC-3: `recover` and `read` above the floor are `NotSealed`; `recover` is contiguous (`Gap` past `last + 1`), accepts identical bytes, refuses other bytes and ordinals below trim; `read` stops at `to`, at `max_bytes` after the first entry, at the first hole (named), and answers `Trimmed` below trim.
- AC-4: Nothing answered is lost at a crash: a `MemDisk` crash sweep (every mutating disk call, over random request sequences) checks every answered entry is held with its bytes (or trimmed by a trim sent), every answered seal still fences and a seal's last covers every answered ordinal; threaded tests fail the fsync under a refusal, an identical retry and a repeat seal decided from a pending record, which must answer `Broken`.
- AC-5: The incarnation is made once and read back at every open; a new directory gets a new id; open refuses with segments and no id file, an id file and no segment, or a header disagreeing with the file.
- AC-6: With the leader held by a test hook until N callers wait, N appends are answered after one fsync; a failed fsync answers every waiter `Broken` and every later request too, until reopen; the failed group is cut back, so a reopen without a crash does not hold it; the staging buffer never passes its cap with many callers.
- AC-7: A torn tail is cut; a bad frame followed by a good one refuses to open; a second opener is refused while the first holds the lock.
- AC-8: Trim drops index entries at once; deleting a dead segment and compacting a mostly-dead one keep exactly the model's state, including floors and fully trimmed epochs, across a crash at each step; a zombie append after full trim, compaction and reopen is still `Fenced`, and a seal answers the true last.
- AC-9: Each bound refuses (`Full`, `TooLarge`) without changing state; the index entry is 32 bytes (asserted); the staging buffer never passes `MAX_STAGED`; reads copy from the file into the caller's buffer.

## Review

Two independent design reviews (2026-12-08), each briefed with the ADR, the draft spec and the code. Both: accept with changes, agreeing on:

- Answers wait for the sync of every state they read, not only their own records (an identical retry answered from unsynced state can lose an acked write).
- Per-epoch `start`/`last`/`lac`/`trim` and every writer's floor survive trim and compaction (a full trim answered `None` and forgot the floor).
- The draft's fixed per-epoch `first` broke ADR 0901 Q7 (surviving replicas refused every append after an ensemble change): replaced by `start` set once plus contiguity.
- A lost or corrupt journal never keeps its incarnation: id in segment headers, mid-file corruption refuses, failed writes truncate back.
- Bounded memory: per-node totals and a staging cap; a segmented journal instead of whole-file rewrites.
- Placement: not `oss-node`; a separate crate (reviewer B's preference, and reviewer A's choice whenever peers may be reader-only nodes, which ADR 0901 allows).
- Reviewer B alone, adopted: contiguous `recover` (a successor dying mid-recovery left a hole that made `L` unclosable), incarnation on append and recover (a wiped peer took a zombie's appends), validation of `lac` and `trim`, a single-opener lock, `read_live` for slice 2, `TooLarge` apart from `Full`. Reviewer A alone, adopted: byte compare on the duplicate path, seal never refused for a writer bound, the failure model stated.

Two code reviews of slice 1a (2026-12-08), both "fix first", agreeing on: a retried append decided `Held` then looking its segment up after the wait could find it compacted away and answer `Corrupt` (now compared before staging, the segment pinned and its file held); an ordinal in `[trim, start)` was acked without being held (now `BelowStart`); the read buffer and the staging buffer had no tested bound; the crash sweeps were single-threaded, so no test failed when a refusal or a repeat seal did not wait (threaded tests added); compaction starved under steady load (now also at rolls); a failed group was not cut back; a short incarnation file bricked an unfinished start; the torn-tail scan read client bytes byte by byte (now walks by declared lengths). Reviewer A alone: epoch `u64::MAX` lost a seal at reopen (now `Invalid`). Reviewer B alone: offsets and the snapshot size are now const-asserted.
