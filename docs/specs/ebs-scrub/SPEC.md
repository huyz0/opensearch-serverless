# Checksum scrub: a holder re-reads what it keeps and copies a bad file again

Status: decided 2026-12-10 after two design reviews and a tie-break (both: S1 (a), S3 (b), S4 (a) changed; split on S2 and S5, the tie-break chose S2 (b) and S5 copy-first-then-swap).

## Problem

ADR 0900 section 4 lists a periodic checksum scrub that repairs from a peer as housekeeping. Item 8 of the EBS plan (/mnt/project-files/design/ebs-plan.md) has it next, after per-node GC. Every file a node copies is checked against its Lucene footer before it is linked into place (docs/specs/ebs-extent-checksums). Nothing checks a file after that. A sector that rots, or a file damaged by a bad disk or a stray write, is still counted as a copy:
- a holder keeps confirming commits that name it, since `on_disk` checks length only;
- the holdings record and the repair walk count the holder as keeping the shard;
- a peer read of it is caught by the reader's check and blames this node for every shard (`peers.rs` puts the peer in its failed window), while this node goes on serving the bad file.

In the S3-backed mode the object store still has every published commit, so a bad local copy costs latency and a copy short. In EBS-only mode a holder's copy is one of the commit's few copies, so a rotten file nobody reads lowers durability without anyone noticing until it is needed.

The extent-checksums spec left a gap on purpose (its O6): files copied before that change are trusted on length for as long as they are held, and nothing re-reads a held byte.

## What exists

- A holder's pins name each extent as `(blob, offset, len)` (`local_copy/held.rs` `sets_from`, `named.rs` `Run`). A holder's extent is one manifest entry, one whole Lucene file with its footer (`copy_gate/plan.rs` `resolve`). So for every pinned extent the file's exact bounds are known. Pins by shard are a `HashMap` (`held.rs`), with no order to resume a walk from.
- The local file holding a pinned extent is often a wider run: a holder joins touching pinned files, possibly of several shards, into one local file of up to 16 MiB (`held_runs.rs`), and a reader's run joins touching files too. Runs may overlap; `Extents::covering(key, offset, len)` returns the one reaching furthest (`extent.rs`). The held extent's bytes are at `offset - run.offset` in that file.
- Claims are per exact `(key, offset, len)` and go only from a narrower extent to a wider run (`claim.rs`, `on_disk` in held.rs). Every delete runs under the named lock with `extents.release` (`evict.rs`). `kept()` checks the extent index under the named lock, never the file (`held.rs`).
- `oss_blob::copy::footer::RunCheck` checks a run of back-to-back files as chunks stream past (about 12,000 MiB/s, provisional, recorded in docs/specs/ebs-extent-checksums VERIFIED). It is `pub(super)` in `oss_blob::copy`.
- A holder copies with its own copiers in two classes of one pace, `publish` and `bulk` (`local_copy/held.rs` `Holders`, docs/specs/ebs-recopy-time R2), from the object store only: peers serve only the reader worker's copies (`worker.rs`; holder peer copies were deferred in docs/specs/ebs-holder-copies). In EBS-only mode a holder repair would have no source.
- A confirmation copies a pinned extent that is not on disk (`on_disk` false), but only when a new commit's confirmation names it: an idle shard is never confirmed again. `held_shards` counts a shard with a file missing; node GC, the drain and the start's reconcile all read it.
- A reader's copies of opened shards are runs with no file lengths kept on disk or in memory after `plan_runs` (`LocalCopies::opened`).
- `Stats.corrupt` counts copies refused by the check; disk reads are not paced today except through the copy pace on writes.

## Questions and options

- **S1, what is scrubbed.**
  - (a) A holder's pinned extents only: each is one file with known bounds, and they are what a commit counts as copies.
  - (b) Also a reader's opened runs: needs each run's file lengths kept per local key (memory a run, or a sidecar), and a reader's copy is a cache in both modes.
- **S2, pace and order.**
  - (a) A disk-read rate, `serverless.copies.scrub.max_bytes_per_sec` (dynamic), walking held shards and their extents in a fixed order with an in-memory cursor; a full cycle takes held bytes / rate. A restart begins the cycle again.
  - (b) As (a) with the cursor kept in a small local file written every few hundred extents, so a node restarting more often than a cycle still reaches every byte.
  - (c) A period (`serverless.copies.scrub.interval`, for example a week) for a full cycle, with the rate derived from held bytes, capped by a maximum rate.
- **S3, default.**
  - (a) On, at a low rate (for example 8 MiB/s: a 1 TiB holder in about 36 hours), since its cost is disk reads and CPU, no object-store request on the success path.
  - (b) Off until measured on a rig: disk reads compete with copies and searches for the volume's IOPS and throughput (gp3: 125 MiB/s baseline).
- **S4, what a bad extent does.**
  - (a) Under the shard's claim (the lock a copy of that run takes), remove the local file that holds it, wider run included; keep the pins. Then copy the extent again at once through the holder's bulk copier (peers first when peer reads are on, else S3). If that copy fails, the extent stays missing: the next confirmation that names it copies it, and the scrub tries again in its next cycle.
  - (b) As (a), and if the copy fails, let go of the shard (pins and record line) so that the repair walk restores its copies elsewhere.
  - (c) Only count and log it; repair by hand.
- **S5, removing a wider run.** A reader's run that holds the bad extent also holds other files. Removing it drops them too. The reader copies them again on its next open; a held extent in the same run is copied again by S4.
- **S6, stats.** In `serverless_copies` (not a stock metric): bytes and extents scrubbed, corrupt found, repaired, unrepaired, cycles finished, and the age of the last finished cycle.
- **S7, out of scope.** The quorum-log replica's journal (it has its own record checksums), reader-only copies (S1 (b)), and a check of files being copied (already done by the copier).

## Decision

Two reviews agreed on S1, S3, S4 and S7, and both found the draft's peer and claim facts false (fixed above). They split on S2 and S5; a third review chose S2 (b) and S5 copy-first-then-swap.
- **S1 (a), pinned extents only,** walked in a total order so a walk can resume: the extent index (`Extents`, ordered by blob key then offset) run by run, checking inside each run the pinned files it holds at their own offsets (one read a run, a file shared by shards read once). A run with no pinned file is skipped. `oss-blob` gains an ordered `next_after(cursor)` on `Extents` and a public whole-file check over `RunCheck`.
- **S2 (b), an advisory cursor** `(blob key, offset)` in a small local file, written with write-then-rename every few hundred runs and never synced; missing or torn, the cycle starts over. Rate `serverless.copies.scrub.max_bytes_per_sec` (dynamic, persisted, not a stock key), one reused buffer, no lock held while reading. Reads go through the page cache (a cached read does not test the media; a plan for that is follow-up).
- **S3 (b), off by default** (rate 0) until a rig measures the disk cost against copies and searches.
- **S4, keep the pins, swap, retry.** A run found bad is re-read under its own claim to rule out a racing write. Then (S5) its good files are kept and the run removed even when the repair copy fails, so bad bytes stop being served or counted. The bad extent is then missing: counted `unrepaired`, retried on a capped backoff (minutes, not a cycle), never reported short and never let go: `held_shards` feeds node GC, the drain and the record, and in the S3-backed mode a failed copy usually means the object store is unavailable fleet-wide. Rejected: letting the shard go (destroys good copies, repair storms) and count only. EBS-only mode: no source until holder peer copies exist, so the scrub there removes and counts; that mode's spec owns peer repair.
- **S5, copy first, then swap; fallback remove-then-copy.** Each good pinned file of the bad run is written to its own exact local key (copied from the run file on disk, footer re-checked as written, synced, under that extent's own claim, released before the next), and the bad file is copied from the object store by calling the copier directly (`copy_pinned` would find the old run and skip). Only then: claim the old run, take the named lock, check that every pinned extent it held is held by its own key on disk or no longer named (not `covering`, which still names the old run), `extents.release` it and delete its file before the lock is dropped. Each split file goes through `settle` so one a let-go freed meanwhile is released. When the extent bound refuses the temporary extra (up to 16 MiB), fall back: remove the run and copy every pinned extent it held from the object store. Never claim a narrower extent while holding the old run's claim.
- **S6** adds `read_errors` (an I/O error is treated like a mismatch), `missing` (a file the index holds that is absent or short: released and copied again), `skipped` (a run let go or copied while read) and an `unrepaired_now` gauge, in a module of their own.
- **S7** as drafted; a narrower run hidden behind a wider one is reached by the index walk.

## As built

- **SC-i: the walk, the check and the counters.** `Extents::next_after` walks the extent index in key, offset, length order and resumes after a run gone meanwhile; `RunCheck` is public. `LocalCopies::scrub_step(cursor, pace, buf)` (crates/node/src/local_copy/scrub.rs) checks the next held run: it finds the files held shards pin wholly inside it (now from the pins' own index under the named lock, SC-iii-a), drops the lock, charges the pace each file and reads it at its own offset in the run's local file, and answers `Clean`, `Skipped` (the run left the index while read), `Bad` with `Corrupt`, `ReadError` or `Missing` (the file absent or short while the index holds the run), or `Ended`. It acts on nothing yet; SC-ii repairs. Counters in `ScrubStats` (runs, files, bytes, corrupt, read_errors, missing, skipped, cycles), drawn in node stats in SC-iii. The pace is the caller's: AC-5's rate and setting come with the thread in SC-iii. Each pinned file is its own read (not one read a run as S1 said), so a `Bad` names the file; a joined run of many small files costs that many opens. The first cut found a run's pinned files by scanning every held shard's sets under the pins lock (about runs x held shards look-ups a cycle, holding up confirmations; code review); SC-iii-a replaced it, below. A run released and held again identically between the read and the index check reads as `Bad`; SC-ii's re-read under the run's claim rules that out before any repair.

- **SC-ii: the repair.** `LocalCopies::scrub_repair(step, now, buf)` (crates/node/src/local_copy/scrub_repair.rs) answers `Raced` (the bad file reads good again under the run's claim; counted `raced`), `Repaired`, `Unrepaired` or `Skipped` (the run went, a split failed for a reason other than the bound or a bad footer, or the swap found a good file not held alone: the run is kept and the next cycle looks again). In S5's order: it writes each good pinned file of the bad run to its own local key from the run's file on disk (`split_out`: the file's own claim; a file left behind with another length is deleted first, one with the right length is checked again; the index slot taken first and given back on failure only if this call took it; the footer checked as a synced create writes it; then `settle`); a split file whose footer fails is bad too. It then copies each bad file alone with the holder's bulk copier (`copy_alone`), and swaps the run out even when a copy failed (`swap_out`: the run's claim, then the named lock, then a check that every other pinned file is held alone on disk, then release and delete before the lock is given back). Only when the bound refuses a split file does it remove the run first and copy each pinned file alone. A failed copy is counted `unrepaired` and goes on a retry list (60 s, doubling to 30 minutes, at most 4,096; past that only a later confirmation copies a dropped file), tried by `scrub_retry(now, buf)`, which forgets a file no shard pins any more or one held again. The split reads are not paced (at most a 16 MiB run); `copy_alone` does not make room when the index is full (a full index retries on the backoff).

- **SC-iii-a: the pins' own index.** `Named` keeps, beside its count map of every named extent, a count map of the extents held shards pin, by key, updated where a held name's extents are put or forgotten (`Named::pinned_in`). A scrub step and the swap's check read it under the named lock: a range look-up by key, no scan of held shards. `EXTENT_BYTES` goes from 400 to 440 for its entry.
- **SC-iii-b: the pace, the cursor and the thread.** The setting is `serverless.copies.scrub.bytes_per_second` (plain bytes, 0 to 1 GiB, dynamic, node scope, default 0), not the `max_bytes_per_sec` name above: it takes no unit, unlike the stock recovery keys. A holder with local copies runs a thread `ebs-scrub` that ticks every second (crates/node/src/boot/copy_confirm/scrub.rs): `LocalCopies::scrub_tick` adds the tick's share of the rate to an allowance capped at one share, walks while it is above zero, and lets a run overdraw it, so the ticks after pay the run back before the walk reads again; at most 4,096 steps a tick. It repairs each `Bad` step at once, at most 8 a tick (a repair's reads and its GET are not charged to the allowance, so a failing disk is repaired at that pace; code review), and tries the due retries every tick, also at rate 0, since a missing extent stays wanted. `ScrubRun` keeps the cursor in `scrub.cursor` in the local copy directory, as `key, offset, len` separated by tabs: written after 256 steps, at the end of a cycle (empty), or a minute after the cursor moved, by a write to `scrub.next` and a rename, never synced; a cursor equal to the one last written is not written again, so a small held set read every second writes nothing each cycle, and the thread writes the cursor once more when it stops; a file that does not parse (read up to 4 KiB) starts the cycle over. A cycle is counted only when the walk moved: a walk over an empty index is none. Node stats show `ScrubStats` under `serverless_copies.scrub` once a cycle has been counted, so a node that never scrubbed shows no section it did not have before.

## Acceptance criteria

- AC-1: a pinned run whose files match their footers is read and counted as scrubbed; nothing is copied or removed; reader-only runs are not read.
- AC-2: a pinned file with a flipped byte is found in the next cycle, copied again from the object store, and counted corrupt and repaired; the shard's pins are unchanged and a confirmation of the shard counts this node.
- AC-3: a bad file inside a joined run that holds good pinned files of two shards: the good files end up held under their own keys with no object-store request, only the bad file is fetched, and the old run is released and deleted.
- AC-4: when the repair copy fails, the old run is still removed, the bad extent is missing and counted unrepaired (`unrepaired_now` 1), `kept()` never counts it, `held_shards` still names the shard, and the extent is retried on a capped backoff until it is copied.
- AC-5: the scrub reads at most the configured rate over a fake clock, follows a change to the persisted setting without a restart, reads nothing at rate 0 or with nothing held, and keeps one buffer and a cursor, never a copy of the pins.
- AC-6: a confirmation racing the swap (driven by a barrier) answers Busy or copies, and never counts a removed run; the scrub holds no lock while reading and never claims a narrower extent while holding a wider run's claim.
- AC-7: a run let go or evicted while read is skipped, not counted corrupt; a split file whose shard let go meanwhile is released.
- AC-8: an injected read error counts `read_errors` and is handled like a mismatch; a file the index holds that is missing or short counts `missing` and is copied again.
- AC-9: a restart halfway through a cycle resumes at the cursor; a torn or missing cursor file starts the cycle over.
- AC-10: when the extent bound refuses the split, the fallback removes the run and copies every pinned extent it held.
- AC-11: request budgets: a cycle over good runs makes no object-store request; a repair makes one GET for the bad file and none for the good files split out.
- AC-12: node stats show the counters under `serverless_copies.scrub` (not a stock metric).
- AC-13: a booted holder in the S3-backed mode with a file damaged on disk reports it corrupt and holds a good copy within a cycle.

## Build slices

- SC-i: `oss-blob` (`Extents::next_after`, public file check) and the scrub walk with its stats, over unit tests (AC-1, AC-5, AC-7, AC-8, AC-12 counters).
- SC-ii: the swap and repair (AC-2 to AC-4, AC-6, AC-10).
- SC-iii: cursor, setting wiring, boot test and budget rows (AC-9, AC-11, AC-12, AC-13).
