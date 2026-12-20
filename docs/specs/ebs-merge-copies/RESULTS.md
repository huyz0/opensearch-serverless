# Results: merge copy amplification

Provisional: one shard on the in-memory directory, published by a real `ShardPublisher` over the in-memory emulator, on the cloud sandbox (4 vCPU). Relative numbers only. Run 2026-12-10 on commit fe8eaf4 plus the test:

```text
cargo test -p oss-writer --release --test merge_measure -- --ignored --nocapture
```

The test is `crates/writer/tests/merge_measure.rs`. Records are 1 KiB log lines (a timestamp, a level, a text message of skewed words), with a refresh and a publish every 200 documents. A cell ingests until the shard holds 16 MiB or 256 MiB of live source. At 50% updates, half the writes replace an earlier document picked uniformly from all of them, so twice the bytes are ingested. Packs are off (`use_packs` would put small segments' files in shared blobs and lower the request counts).

- **Copy bytes** are the bytes of the files each published commit adds to the one before: what a holder fetches, and what a reader's local copy fetches in any storage mode. The test checks them against the emulator's uploaded bytes; the two are equal except for manifests, which add at most an eighth.
- **GETs** group each commit's added files as the publisher uploads them: one blob a segment, with the commit points carried in the last blob. Each blob is fetched in runs of at most 16 MiB. This is a per-blob model, not one run over the whole commit.
- **PUTs** are the emulator's own count: segment blobs and register swaps.
- The tier columns set `segments_per_tier` and `max_merge_at_once` together. No cell runs today's node default, 8/10 at 64 MiB; the nearest is 8/8 at 64 MiB.

## M1

| shard | tier/at once | cap | updates | ingested MiB | flushed MiB | merged MiB | scratch MiB | merged/flushed | copy B/B ingested | GETs/MiB | PUTs/MiB | end segs (max) | end files | publishes |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| 16 MiB | 8/8 | 64 MiB | 0% | 16 | 22.5 | 62.0 | 0.0 | 2.76 | 5.09 | 5.19 | 10.2 | 5 (8) | 96 | 82 |
| 16 MiB | 16/16 | 64 MiB | 0% | 16 | 22.5 | 32.9 | 0.0 | 1.46 | 3.38 | 5.12 | 10.2 | 7 (16) | 134 | 82 |
| 16 MiB | 32/32 | 64 MiB | 0% | 16 | 22.5 | 15.0 | 0.0 | 0.67 | 2.32 | 5.12 | 10.2 | 20 (32) | 381 | 82 |
| 16 MiB | 8/8 | 512 MiB | 0% | 16 | 22.5 | 62.0 | 0.0 | 2.76 | 5.09 | 5.19 | 10.2 | 5 (8) | 96 | 82 |
| 16 MiB | 16/16 | 512 MiB | 0% | 16 | 22.5 | 32.9 | 0.0 | 1.46 | 3.38 | 5.12 | 10.2 | 7 (16) | 134 | 82 |
| 16 MiB | 32/32 | 512 MiB | 0% | 16 | 22.5 | 15.0 | 0.0 | 0.67 | 2.32 | 5.12 | 10.2 | 20 (32) | 381 | 82 |
| 16 MiB | 8/8 | 64 MiB | 50% | 32 | 45.4 | 132.7 | 0.0 | 2.92 | 5.42 | 24.42 | 29.5 | 7 (8) | 158 | 165 |
| 16 MiB | 16/16 | 64 MiB | 50% | 32 | 45.4 | 89.8 | 0.0 | 1.98 | 4.23 | 42.39 | 47.5 | 15 (16) | 342 | 165 |
| 16 MiB | 32/32 | 64 MiB | 50% | 32 | 45.4 | 65.7 | 0.0 | 1.45 | 3.58 | 76.61 | 81.7 | 10 (32) | 227 | 165 |
| 16 MiB | 8/8 | 512 MiB | 50% | 32 | 45.4 | 132.7 | 0.0 | 2.92 | 5.42 | 24.42 | 29.5 | 7 (8) | 158 | 165 |
| 16 MiB | 16/16 | 512 MiB | 50% | 32 | 45.4 | 89.8 | 0.0 | 1.98 | 4.23 | 42.39 | 47.5 | 15 (16) | 342 | 165 |
| 16 MiB | 32/32 | 512 MiB | 50% | 32 | 45.4 | 65.7 | 0.0 | 1.45 | 3.58 | 76.61 | 81.7 | 10 (32) | 227 | 165 |
| 256 MiB | 8/8 | 64 MiB | 0% | 256 | 359.3 | 1354.1 | 0.0 | 3.77 | 6.50 | 5.25 | 10.3 | 9 (15) | 172 | 1311 |
| 256 MiB | 16/16 | 64 MiB | 0% | 256 | 359.3 | 969.0 | 0.0 | 2.70 | 5.10 | 5.21 | 10.2 | 21 (23) | 400 | 1311 |
| 256 MiB | 32/32 | 64 MiB | 0% | 256 | 359.3 | 818.4 | 0.0 | 2.28 | 4.56 | 5.24 | 10.2 | 9 (37) | 172 | 1311 |
| 256 MiB | 8/8 | 512 MiB | 0% | 256 | 359.3 | 1813.3 | 0.0 | 5.05 | 8.29 | 5.38 | 10.3 | 10 (10) | 191 | 1311 |
| 256 MiB | 16/16 | 512 MiB | 0% | 256 | 359.3 | 1533.6 | 0.0 | 4.27 | 7.30 | 5.36 | 10.2 | 15 (17) | 286 | 1311 |
| 256 MiB | 32/32 | 512 MiB | 0% | 256 | 359.3 | 1395.6 | 0.0 | 3.88 | 6.82 | 5.38 | 10.2 | 19 (33) | 362 | 1311 |
| 256 MiB | 8/8 | 64 MiB | 50% | 512 | 721.4 | 2730.4 | 0.0 | 3.79 | 6.90 | 51.11 | 56.1 | 19 (22) | 426 | 2622 |
| 256 MiB | 16/16 | 64 MiB | 50% | 512 | 721.4 | 1986.4 | 0.0 | 2.75 | 5.58 | 58.33 | 63.4 | 27 (31) | 590 | 2622 |
| 256 MiB | 32/32 | 64 MiB | 50% | 512 | 721.4 | 1643.1 | 0.0 | 2.28 | 4.90 | 58.30 | 63.3 | 18 (43) | 391 | 2622 |
| 256 MiB | 8/8 | 512 MiB | 50% | 512 | 721.4 | 4025.1 | 0.0 | 5.58 | 9.28 | 23.38 | 28.2 | 5 (11) | 108 | 2622 |
| 256 MiB | 16/16 | 512 MiB | 50% | 512 | 721.4 | 3307.5 | 0.0 | 4.59 | 7.99 | 26.95 | 31.8 | 15 (18) | 314 | 2622 |
| 256 MiB | 32/32 | 512 MiB | 50% | 512 | 721.4 | 2879.4 | 0.0 | 3.99 | 7.22 | 35.40 | 40.3 | 7 (34) | 146 | 2622 |

Scratch, meaning bytes written and then deleted before any sync, was 0 in every cell, so it is not discussed below.

## What it shows

- **Merges, not refreshes, are most of what a copy fetches.** A byte ingested costs 2.3 to 9.3 bytes of copies, and merges write 0.7 to 5.6 times what refreshes flush. In the cell nearest today's default (8/8 at 64 MiB), a 256 MiB shard rewrites each byte 3.8 times, close to the spec's guess of about 3.
- **A higher tier cuts copy bytes but multiplies files.** Going from 8/8 to 32/32 cuts copy bytes by 18 to 54%: -54% at 16 MiB (5.1 to 2.3 bytes a byte), -30% at 256 MiB with the 64 MiB cap, and -18% at 256 MiB with the 512 MiB cap. The cost moves to files at rest. The files a cold open reads grow from 96 to 381 at 16 MiB, and peak segment counts grow from 8 to 32 at 16 MiB and from 15 to 37 at 256 MiB.
- **With updates, a higher tier costs requests.** Each publish uploads the new live-docs file of every segment its deletes touched, one blob each. PUTs and holder GETs per MiB ingested therefore follow the segment count. For a 16 MiB shard at 50% updates, PUTs are 30, 48 and 82 per MiB at 8/8, 16/16 and 32/32, and GETs are 24, 42 and 77.
  - Without updates, about 10 PUTs and 5 GETs per MiB whatever the tier: one segment blob and one register swap per publish. The refresh rate sets this, not the merge policy.
  - This test spreads updates uniformly over all documents. Log-style updates that mostly hit recent documents would touch fewer segments.
- **A larger cap costs more copies.** At 256 MiB, raising `max_merged_segment` from 64 MiB to 512 MiB raises copy bytes by 28 to 50% across the six cells (6.5 to 8.3 at 8/8 without updates; 4.9 to 7.2 at 32/32 with updates), because segments past 32 MiB keep merging.
  - Stock's 5 GB would be further along that curve. The node default of 64 MiB is the cheaper one here.
  - With updates, the larger cap cuts requests through fewer segments: 56 to 28 PUTs per MiB at 8/8, and 63 to 40 at 32/32.

## For the decision

M2 (c) stays rejected unless M1 shows copy bytes and requests per MiB ingested falling by a named margin while files per commit do not rise. No cell shows that. Every setting that cuts copy bytes raises the files at rest, and with updates it raises requests too. So no storage-mode default changes. M2 (b), the per-index keys, lets an index trade copy bytes against files and requests for its own write mix.

Found separately: under updates, a publish's PUTs scale with the number of segments its deletes touch, one live-docs blob each. Folding a commit's live-docs files into one blob would cut that in every storage mode. It is recorded in the plan as a follow-up.

## M3 trigger

Provisional, same sandbox: six nodes in three zones over the S3 emulator with the Java shell's latency profile, run as the re-copy rig runs them (a GET streamed at 2 MiB/s, holders paced at 8 MiB/s, a sixteenth of the 128 MiB/s default), publishes gated under `enforce` (writer plus one holder). The merge is scaled by the same sixteenth: about 64 MiB stands for the 1 GiB cap. A one-shard index `big` is filled with 64 MiB under a tier of 64, so nothing merges. An 8-shard index `active` then publishes through the gate every 250 ms: a write to each shard, then a refresh. After a 60 s baseline window, `big`'s `index.merge.policy.segments_per_tier` is lowered to 4, and its next refresh merges about 90 MiB into new segments and publishes that commit through the gate. The cell compares the active refreshes' p99 over the merge commit's span with the baseline window's p99 in the same fleet, three times:

```text
cargo test --release -p oss-node --all-features --test ebs_merge_pace_measure -- --ignored --nocapture
```

| run | big segments before / after | merged MiB | merge commit s (refreshes refused) | passes | baseline p50 / p99 ms (n) | during merge p50 / p99 ms (n) | p99 rise | failed |
|---|---|---|---|---|---|---|---|---|
| 0 | 12 / 4 | 89.9 | 54.5 (12) | 1 | 1508 / 1846 (31) | 1527 / 1893 (27) | +2.5% | 0 |
| 1 | 13 / 5 | 90.3 | 55.0 (12) | 1 | 1551 / 1767 (31) | 1567 / 1825 (27) | +3.3% | 0 |
| 2 | 12 / 4 | 89.9 | 54.7 (12) | 1 | 1534 / 1846 (30) | 1537 / 1858 (28) | +0.7% | 0 |
median p99 rise +2.5% (a separate pace for merge copies is built past +5%)

An earlier set of three runs of the same cell, before the `passes` column was added, read -0.8%, +5.3% and +2.3% (median +2.3%). Log: `merge_pace_measure_2026-12-10.log` in the project's design folder.

- **The median p99 rise is +2.5%, under the 5% bound,** so M3 (b), a separate pace for merge copies, is not built. Read the p99 column with care: each window holds about 30 samples, so its "p99" is the slowest publish, and one run of six (+5.3% in the earlier set) went past the bound on its own. The p50 moves by 1% or less in every run. This cell shows no rise it can resolve; it does not prove there is none below about 5%.
- **The merging shard itself waits.** Its merge commit took about 55 s to publish, and 12 of its refreshes were refused in that time because its copies missed their deadline. The holder fetches the merged segment's runs one after another, each a GET streamed at 2 MiB/s, so the floor is about 45 s (90 MiB at 2 MiB/s), not the 11 s the 8 MiB/s pace alone allows; the re-copy measurement found the same one-GET-at-a-time bound and names parallel GETs as its gain R1 (`docs/specs/ebs-recopy-time/RESULTS.md`). Under `enforce`, the shard's writes since the merge stay unpublished for that long; under `observe` they are not held. This is the merging index's own refresh lag, not interference with other shards; it is recorded in the plan as a follow-up (fetch a large ask's runs in parallel, or price its deadline by its bytes at the stream rate).
- The 90 MiB merge is larger than the 64 MiB that a sixteenth of the 1 GiB cap would give, so it overstates the cap's case. Baseline and merge windows run in the same fleet, one after the other.
