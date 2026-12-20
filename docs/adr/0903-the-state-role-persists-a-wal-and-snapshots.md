# 0903: The state role keeps registers in memory, behind a write-ahead log and snapshots

**Status:** Accepted for the branch `feature/ebs-mode` (ADR 0900 slice 4, [ADR 0902](0902-the-state-role-is-a-raft-group-of-registers.md) S7 and S8 step 2), 2026-12-10, after two independent design reviews briefed with the requirements. They agreed on the large question and differed on two details, which the author decided (see "Review"). This ADR covers the whole persistence slice; the log is built, the snapshot, compaction and InstallSnapshot steps follow it.

## Context

Slice 1 keeps the log and registers in memory. A replica that restarts must come back with its vote, its term and every entry it ever acknowledged, or two leaders can win one term and an acked write can vanish. Registers are small (most under 1 KiB; the seam allows 16 MiB), the catalog eventually reaches about 100 GB, and ADR 0900 splits that into ordered ranges, each its own Raft group.

## Decision

### P1. Registers stay in memory; the log is the write-ahead log; snapshots bound the log

No on-disk register structure and no LSM dependency. A group holds its registers in memory, bounded by `max_bytes`, and range splitting (ADR 0900 slice 6) keeps each group small. Both reviewers chose this over a paged on-disk map: it needs no per-read I/O, replay is a pure function of the log, and an on-disk map would be a second crash-consistent structure beside the log. Until ranges exist a single group is limited by memory, and the cap is stated, not hidden: **a group holds at most 256 MiB of registers** (the default `max_bytes` moves from 1 GiB to 256 MiB with the snapshot step; a write past it answers `Refused`), so the root group suits catalogs under that size, and the ADR does not claim 100 GB. We move to an on-disk map if a range cannot be split, a measured restart exceeds the failover budget, or the catalog must sit in one group before ranges.

### P2. Log format: CRC frames, segments, truncation as a record

A frame is `len u32 | crc32 u32 | kind u8 | body`, the CRC over kind and body, the length at most 16 MiB plus 64 KiB. Kinds: the hard state (term, vote), an entry, and `Truncate(from)`. A `Persist` is written as its hard state, then its truncation, then its entries, in one append. **A truncation is a record, not a cut of the file**, so it lands in the same append and the same fsync as the entries that follow it, and a torn write cannot leave the cut without them. Segments are files `wal-<n>`; the next record after a segment reaches its limit starts a new one: the old one is synced, the new one created, the directory synced, and only then written, and it opens with the current hard state so removing old segments can never lose the vote.

### P3. Group fsync

The host writes every `Persist` as it arrives and syncs once for however many were written; `Synced{seq}` for a persist is reported after a sync that began after its write, so one fsync answers every earlier seq in order. **A failed fsync is fatal:** the replica stops and restarts from its disk; a retry proves nothing about what reached it.

### P4. Recovery

Segments are read in order. In the last segment the first bad frame (short, over-long, bad CRC, undecodable) ends the log and the file is cut there. A bad frame in an earlier segment, an entry whose index does not follow, or a hard state going back in term is **corruption: the replica refuses to start** rather than serve it. A restarted replica has commit and applied at zero until the snapshot step, then re-applies as the leader reports the commit index.

### P5. Snapshots, compaction and InstallSnapshot (built)

Built as one step, because compacting without InstallSnapshot strands a lagging follower. As built: a snapshot is written when `snapshot_every` entries were applied since the last, **synced, then the log is cut** (core `compact`, WAL `compact_to` deletes whole sealed segments covered by it and syncs the newest segment first, so the hard state they held is durable elsewhere); each segment after the first opens with hard state and a `Start(last index)` record, a `Rebase(index)` record drops the log when a snapshot replaces it; recovery reads the oldest segment's start as the base, takes a cut below it as replacing entries a deleted segment held, and refuses a cut below a snapshot rebase; a restart that finds its newest segment without a start opens a fresh one. The restart loads the newest valid snapshot, keeps the log above it if its entry at the snapshot index has the snapshot's term and otherwise rebases. The pre-image overlay below is not built: the scan blocks applies, so snapshot bytes are bounded by the 256 MiB cap only. The design as decided:


Taken when log bytes since the last exceed the larger of 64 MiB and a quarter of the register bytes; a pre-image overlay lets applies continue while the scan streams, bounded by a byte cap (abort and retry past it). The file is a header (index, term, membership), CRC-framed sorted chunks of (key, generation, value), and a trailer with the count and the state digest, **whose validity is the commit marker** (no rename; the file is synced and the directory synced before older snapshots and covered segments are deleted). Recovery takes the newest valid snapshot, else the previous, replays the log after it, and sets applied to its index. The core gains `snapshot_index`/`snapshot_term` and an InstallSnapshot message for a follower behind the log's floor; chunks stream from the durable file in at most 1 MiB, the follower writes them through a `Persist` variant and answers with its received offset, which makes the transfer resumable. A wiped replica returning under its old id would forget its vote: it rejoins as a new member (ADR 0902 S8 step 5).

### P6. The simulated disk

`SimDisk` loses unsynced bytes at a crash (a random prefix stays, its last byte sometimes flipped), loses a created file whose directory entry was not synced, fails a sync on demand, and can flip a byte of synced data. Planted faults, each of which the simulation must find: a sync that does not sync, a new segment not made durable before use, a truncation never written. A lying fsync cannot be defended against and is out of scope.

## Cost

No object-store request. Per acknowledged write, one WAL append and, shared by every write waiting, one fsync; at light load about one fsync per ack and under load fewer (not yet measured on a real disk: slice 3). Memory: registers (at most `max_bytes`) plus the in-memory log until the snapshot step compacts it.

## Consequences

- **Easier:** crash tests are exact (a byte-level disk model), recovery is a pure replay, nothing but the log needs to be crash-consistent in this step.
- **Harder:** restart reads the whole snapshot and tail (estimated one to three seconds for 256 MiB, not measured); the group size cap is real until ranges.
- **Ruled out:** an LSM or database dependency, a physical truncate of the log, retrying a failed fsync.

## Review

Both reviews chose in-memory registers with a log and snapshot file, bounded per range, 64 MiB segments, CRC frames, group fsync with fatal failure, a bounded pre-image or frozen cut, chunked resumable snapshot streaming, and the sub-slice order (sim disk, log, group fsync, snapshot, compaction, InstallSnapshot). They differed on (a) truncation as a physical cut after deleting later segments versus a record, and (b) snapshot rename plus directory sync versus the trailer as commit marker. The author took the record (it is atomic with the following append and cannot tear) and the trailer (needs no rename in the disk seam). Both choices are the simpler of each pair and the simulation covers both; a reviewer who prefers the other can reopen them with a failing seed.
